//! One pass of the controller loop over a block of IQ: read it, record
//! it, run the frontend, then hand it to Cluster or to the demodulator.

use std::ops::ControlFlow;

use super::{
    Complex, DEFAULT_FFT_SIZE, DIAG_LOG_INTERVAL, DspState, DspToUi, IQ_READ_PAIRS,
    ORBCOMM_STATS_INTERVAL, ReadOutcome, SOURCE_READ_WAIT, SharedFftBuffer, SourceType, Stereo,
    VFO_OUTPUT_PADDING, acars_decode_tap, activity_log, apt_decode_tap, audio, bias, cluster,
    health, iq_loss, lrpt_decode_tap, mpsc, orbcomm_decode_tap, poll_rtl_tcp_connection_state,
    radio, recording_write_error_message, scanner, scanner_carrier_present, source::Ended,
    sstv_decode_tap, stop_source, transcription, wefax_decode_tap,
};
use sdr_pipeline::source_manager::IqLossSnapshot;

mod faults;
mod post_demod;
mod taps;

/// Buffers that every block reuses.
pub(super) struct Buffers {
    pub(super) iq: Vec<Complex>,
    pub(super) processed: Vec<Complex>,
    pub(super) fft: Vec<f32>,
    pub(super) audio: Vec<Stereo>,
}

impl Buffers {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            iq: vec![Complex::default(); IQ_READ_PAIRS],
            processed: vec![Complex::default(); IQ_READ_PAIRS],
            fft: vec![0.0; DEFAULT_FFT_SIZE],
            audio: Vec::new(),
        }
    }
}

/// Counters and the deadline of the periodic diagnostic log.
pub(super) struct Diagnostics {
    /// Diagnostic: total stereo frames handed to the audio sink
    /// since the last `Start`. Paired with `diag.log_at` to emit
    /// a periodic `info` log so we can confirm the pipeline is
    /// actually producing audio without flooding the log every
    /// DSP block.
    pub(super) audio_frames_written: u64,
    /// Diagnostic: total IQ samples read from the source since
    /// the last `Start`. Logged alongside `diag.audio_frames_written`
    /// so the ratio (expected: `source_sample_rate /
    /// audio_sample_rate`) makes USB-vs-DSP bottlenecks visible.
    pub(super) iq_samples_read: u64,
    /// Next wall-clock deadline for the periodic diagnostic log.
    pub(super) log_at: std::time::Instant,
    /// What the decoders and the audio path counted, and what of it was
    /// logged.
    pub(super) activity: activity_log::Log,
    pub(super) faults: faults::Faults,
}

impl Diagnostics {
    /// The state of a new engine.
    pub(super) fn new() -> Self {
        Self {
            audio_frames_written: 0,
            iq_samples_read: 0,
            log_at: std::time::Instant::now(),
            activity: activity_log::Log::new(),
            faults: faults::Faults::new(),
        }
    }
}

/// What one read produced.
#[derive(Clone, Copy)]
struct IqBlock {
    /// Samples now in `state.bufs.iq`.
    count: usize,
    /// The source's loss counters at this read, when it reports them.
    loss: Option<IqLossSnapshot>,
    /// The source's continuity marker at this read, when it has one.
    segment: Option<u64>,
}

/// Read one block of IQ data from the source, process it, and send FFT data
/// to the UI.
pub(super) fn process_iq_block(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    fft_shared: &SharedFftBuffer,
) {
    if !cluster::ready_to_read(state, dsp_tx) {
        return;
    }
    let Some(block) = read_block(state, dsp_tx) else {
        return;
    };
    let IqBlock {
        count: iq_count,
        loss,
        segment,
    } = block;
    if !cluster::accept_read(state, dsp_tx, loss.map(|snapshot| snapshot.read)) {
        return;
    }
    record_iq(state, dsp_tx, block);
    activity_log::tick(state);
    let Some(processed_count) = run_frontend(state, dsp_tx, fft_shared, iq_count) else {
        return;
    };
    if state.scan.cluster.is_some() {
        // The cluster path consumes full-width IQ and owns this
        // interval exclusively, including all silent probes. It can move
        // the receiver, so the health line comes first.
        health::observe(state, iq_count, loss, segment);
        cluster::process(state, dsp_tx, processed_count);
        return;
    }
    // A block the VFO could not translate ends here, before the scanner
    // counts it. A demodulator error does not: the tick still runs.
    if processed_count > 0 {
        if demodulate(state, dsp_tx, processed_count).is_break() {
            return;
        }
        // Now the squelch has measured this block too, and the scanner has
        // not left its channel yet.
        health::observe(state, iq_count, loss, segment);
    }
    scanner::sample_tick(state, dsp_tx, iq_count);
}

/// Read one block into `state.bufs.iq`. `None` when there is nothing to
/// process: no source, an idle read, the end of the stream, or an error.
fn read_block(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>) -> Option<IqBlock> {
    if state.source.is_none() {
        // Reachable after `rebuild_rtl_tcp_source` fails `start()`.
        // Tear the rest of the session down through `cleanup()` so the
        // sink / recorders / ACARS lock don't outlive the source (#693).
        tracing::warn!("process_iq_block called without source");
        stop_source(state, dsp_tx, Ended::ReconnectFailed);
        return None;
    }
    let read_len = scanner::iq_read_len(state);
    let Some(source) = &mut state.source else {
        return None;
    };

    match source.read_samples(&mut state.bufs.iq[..read_len], SOURCE_READ_WAIT) {
        Ok(ReadOutcome::Idle) => {
            let now = (state.clock)();
            if state.iq_loss.status_due(now) {
                state.iq_loss.observe(source.iq_loss(), dsp_tx, false, now);
            }
            None
        }
        Ok(ReadOutcome::EndOfStream) => {
            tracing::info!("source reached EOF");
            cluster::range_lost(state, dsp_tx);
            stop_source(state, dsp_tx, Ended::EndOfFile);
            None
        }
        Ok(ReadOutcome::Samples { count, .. }) => {
            let loss = source.iq_loss();
            // A read never straddles a boundary, so this is the marker of
            // every sample in the block.
            let segment = source.read_segment();
            state.iq_loss.observe(loss, dsp_tx, false, (state.clock)());
            let n = count.get();
            state.diag.iq_samples_read = state.diag.iq_samples_read.saturating_add(n as u64);
            log_pipeline_rates(state);
            Some(IqBlock {
                count: n,
                loss,
                segment,
            })
        }
        Err(e) => {
            read_failed(state, dsp_tx, &e);
            None
        }
    }
}

/// Log the IQ and audio rates every `DIAG_LOG_INTERVAL`.
fn log_pipeline_rates(state: &mut DspState) {
    // Periodic rate diagnostic. Logs IQ read rate + audio
    // output rate side-by-side so USB-vs-DSP bottlenecks
    // are immediately visible: expected ratio is roughly
    // `source_sample_rate / audio_sample_rate`. If IQ
    // drops below the configured source rate, USB is
    // starved; if audio drops below IQ/ratio, the DSP
    // chain is behind.
    if state.diag.log_at.elapsed() >= DIAG_LOG_INTERVAL {
        let elapsed = state.diag.log_at.elapsed().as_secs_f64().max(f64::EPSILON);
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let iq_rate_sps = (state.diag.iq_samples_read as f64 / elapsed).round() as u64;
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let audio_rate_fps = (state.diag.audio_frames_written as f64 / elapsed).round() as u64;
        tracing::info!(
            iq_samples = state.diag.iq_samples_read,
            iq_rate_sps,
            audio_frames = state.diag.audio_frames_written,
            audio_rate_fps,
            "pipeline rates"
        );
        state.diag.iq_samples_read = 0;
        state.diag.audio_frames_written = 0;
        state.diag.log_at = std::time::Instant::now();
    }
}

/// A read returned an error: wait for the user when `rtl_tcp` needs a
/// decision, otherwise report it and stop the source.
fn read_failed(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, e: &sdr_types::SourceError) {
    // A terminal rtl_tcp denial requires a user decision. Keep
    // the sticky commands available for Retry and Take control.
    if state
        .source
        .as_ref()
        .and_then(|source| source.rtl_tcp_connection_state())
        .is_some_and(|s| s.needs_user_action())
    {
        state.rtl_tcp.poll_at = std::time::Instant::now();
        poll_rtl_tcp_connection_state(state, dsp_tx);
        return;
    }
    tracing::error!("fatal source error: {e}");
    cluster::range_lost(state, dsp_tx);
    if !bias::report_if_lost(state, dsp_tx, e) {
        let message = format!("Source error: {}", e.cause());
        let _ = dsp_tx.send(if state.source_type == SourceType::Airspy {
            DspToUi::ReceiverFailed(message)
        } else {
            DspToUi::Error(message)
        });
    }
    stop_source(state, dsp_tx, Ended::ReadFailed);
}

fn record_iq(state: &mut DspState, dsp_tx: &mpsc::Sender<DspToUi>, block: IqBlock) {
    let IqBlock {
        count,
        loss,
        segment,
    } = block;
    // Write raw IQ samples to recording file (before any processing).
    if let Some(writer) = &mut state.recording.iq_writer {
        match writer.write_iq(&state.bufs.iq[..count]) {
            Ok(()) => state.iq_loss.written(loss, segment),
            Err(e) => {
                tracing::warn!("IQ recording write error: {e}");
                iq_loss::stop_recording(
                    state,
                    dsp_tx,
                    Some(recording_write_error_message("IQ", &e)),
                );
            }
        }
    }
}

/// Process through IQ frontend (decimation, DC blocking, FFT). Returns
/// the number of samples now in `state.bufs.processed`, or `None` when the
/// frontend failed.
fn run_frontend(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    fft_shared: &SharedFftBuffer,
    iq_count: usize,
) -> Option<usize> {
    match state.frontend.process(
        &state.bufs.iq[..iq_count],
        &mut state.bufs.processed,
        &mut state.bufs.fft,
    ) {
        Ok((processed_count, fft_ready)) => {
            if fft_ready {
                publish_fft(state, fft_shared);
            }
            Some(processed_count)
        }
        Err(e) => {
            cluster::frontend_failed(state, dsp_tx, &e);
            state.diag.faults.frontend.warn((state.clock)(), e);
            None
        }
    }
}

fn publish_fft(state: &mut DspState, fft_shared: &SharedFftBuffer) {
    // Write FFT data to shared buffer (zero allocation — no Vec
    // cloned across threads, avoiding glibc arena fragmentation).
    let cluster_center_hz = cluster::panel_center(state);
    if cluster_center_hz.is_some() || cluster::on_manual_center(state) {
        fft_shared.write_frame(
            &state.bufs.fft,
            crate::fft_buffer::FftGeometry {
                source_id: state.source_id,
                local_tuner: matches!(state.source_type, SourceType::Airspy | SourceType::RtlSdr),
                converter_offset_hz: state.converter_offset_hz,
                iq_inverted: state.frontend.invert_iq(),
                center_hz: state.center_freq,
                span_hz: state.frontend.sample_rate(),
                cluster_center_hz,
            },
        );
    }
    state.bufs.fft.fill(0.0);
}

/// Run the decoder taps, the VFO and the demodulator over one frontend
/// block. `Break` when the VFO failed and the block must not be counted.
fn demodulate(
    state: &mut DspState,
    dsp_tx: &mpsc::Sender<DspToUi>,
    processed_count: usize,
) -> ControlFlow<()> {
    taps::acars(state, dsp_tx, processed_count);
    taps::orbcomm(state, dsp_tx, processed_count);

    let radio_input = match run_vfo(state, processed_count) {
        Ok(Some(vfo_count)) => &state.channel.vfo_buf[..vfo_count],
        // No VFO configured — pass frontend output directly (fallback).
        Ok(None) => &state.bufs.processed[..processed_count],
        Err(e) => {
            state.diag.faults.vfo.warn((state.clock)(), e);
            return ControlFlow::Break(());
        }
    };

    // Meteor-M LRPT decode tap (#469). Only runs in
    // LRPT mode — the demod is a silent passthrough
    // sized so `radio_input` is at the LRPT working
    // sample rate (144 ksps), which is exactly what
    // the QPSK demod + FEC chain expects. Tapped
    // BEFORE `radio.process` so we read the IQ
    // before the passthrough discards it; harvested
    // scan lines flow into the shared `LrptImage`
    // the live viewer reads from.
    if state.radio.current_mode() == sdr_types::DemodMode::Lrpt {
        lrpt_decode_tap(
            &mut state.lrpt.decoder,
            state.lrpt.image.as_ref(),
            radio_input,
            &mut state.lrpt.init_failed,
            state.lrpt.downlink,
        );
    }

    // Process through radio module for audio output.
    let max_out = state.radio.max_output_samples(radio_input.len());
    state.bufs.audio.resize(max_out, Stereo::default());
    match state.radio.process(radio_input, &mut state.bufs.audio) {
        Ok(audio_count) => post_demod::audio_block(state, dsp_tx, audio_count),
        Err(e) => state.diag.faults.radio.warn((state.clock)(), e),
    }
    ControlFlow::Continue(())
}

/// Pass through `RxVfo`: frequency translate, resample, channel filter.
/// `Ok(Some(n))`: `n` samples are in `state.channel.vfo_buf`. `Ok(None)`: no VFO
/// is configured.
fn run_vfo(
    state: &mut DspState,
    processed_count: usize,
) -> Result<Option<usize>, sdr_types::DspError> {
    let Some(vfo) = &mut state.channel.vfo else {
        return Ok(None);
    };
    // Size VFO output buffer generously for resampling expansion.
    let demod_cfg = state.radio.demod_config();
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let ratio = (demod_cfg.if_sample_rate / state.frontend.effective_sample_rate()).ceil() as usize;
    let vfo_out_size = processed_count * ratio.max(1) + VFO_OUTPUT_PADDING;
    state
        .channel
        .vfo_buf
        .resize(vfo_out_size, Complex::default());

    vfo.process(
        &state.bufs.processed[..processed_count],
        &mut state.channel.vfo_buf,
    )
    .map(Some)
}
