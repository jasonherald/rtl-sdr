//! Controller, frontend, cluster selection and sink on a simulated local receiver.
use super::*;
use crate::messages::{ClusterEvent, ClusterSpeech, ClusterWindowRequest, SourceSelectionId};
use sdr_pipeline::source_manager::IqLossSnapshot;
use sdr_scanner::{ChannelKey, ScannerChannel};
use sdr_types::{DemodMode, SourceError};
use std::f64::consts::TAU;

mod bookmarks;
mod comparison;
mod onset;
use bookmarks::bookmark;
mod handoffs;
mod range;
mod rotation;
mod rtl;

const TUNER_BAND: std::ops::RangeInclusive<u32> = 24_000_000..=1_750_000_000;
const CENTER: u32 = 146_000_000;
const RATE: u32 = 200_000;
const AUDIO_READ_FRAMES: usize = 480;
const OFFSET: i32 = 25_000;
const MANUAL_OFFSET: f64 = 2_000.0;
const BANDWIDTH: f64 = 12_500.0;
const READ_LEN: usize = RATE as usize / 100; // 10 ms
const VOICE_HZ: f64 = 1_000.0;
const DEVIATION_HZ: f64 = 1_500.0;
const AMPLITUDE: f32 = 0.4;
const GATE_DB: f32 = -40.0;
const PCM_FLOOR: f32 = 1e-3;
const HANG_MS: u32 = 50;
const EDGE_GUARD: u32 = 10_000;
const MAX_PROBE_READS: usize = 40;

#[derive(Clone, Copy)]
enum Input {
    Upper,
    Burst,
    Lower,
    Quiet,
    Gap,
    Disconnected,
}

// Both frequencies complete an integer number of cycles per read.
#[allow(clippy::cast_possible_truncation, reason = "unit amplitude IQ")]
fn upper_iq() -> Vec<Complex> {
    (0..RATE / 100)
        .map(|n| {
            let t = TAU * f64::from(n) / f64::from(RATE);
            let phase = f64::from(OFFSET) * t - DEVIATION_HZ / VOICE_HZ * (VOICE_HZ * t).cos();
            let (q, i) = phase.sin_cos();
            Complex::new(i as f32, q as f32) * AMPLITUDE
        })
        .collect()
}

struct LocalReceiver {
    deferred: Option<mpsc::Sender<f64>>,
    confirm: Option<mpsc::Receiver<()>>,
    bands: &'static [std::ops::RangeInclusive<u32>],
    signal: Vec<Complex>,
    rates: [f64; 1],
    input: mpsc::Receiver<Input>,
    tunes: mpsc::Sender<f64>,
    failures: mpsc::Receiver<SourceError>,
    loss: IqLossSnapshot,
}

impl Source for LocalReceiver {
    fn name(&self) -> &'static str {
        "simulated Airspy"
    }
    fn start(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SourceError> {
        Ok(())
    }
    fn tune(&mut self, hz: f64) -> Result<(), SourceError> {
        self.deferred
            .as_ref()
            .expect("a deferred tune cannot confirm cluster coverage")
            .send(hz)
            .unwrap();
        Ok(())
    }
    fn tune_now(&mut self, hz: f64) -> Result<(), SourceError> {
        self.tunes.send(hz).unwrap();
        if let Some(reply) = self.confirm.take() {
            reply.recv().unwrap();
        }
        self.failures.try_recv().map_or(Ok(()), Err)
    }
    fn tune_fresh(&mut self, hz: f64) -> Result<(), SourceError> {
        self.tune_now(hz)?;
        self.input.try_iter().for_each(drop);
        Ok(())
    }
    fn tuner_bands(&self) -> &[std::ops::RangeInclusive<u32>] {
        self.bands
    }
    fn sample_rates(&self) -> &[f64] {
        &self.rates
    }
    fn sample_rate(&self) -> f64 {
        self.rates[0]
    }
    fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
        unreachable!("an in-window scan must preserve the capture rate")
    }
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        Some(self.loss)
    }
    fn read_samples(
        &mut self,
        output: &mut [Complex],
        _max_wait: std::time::Duration,
    ) -> Result<ReadOutcome, SourceError> {
        let block = &mut output[..READ_LEN];
        match self.input.try_recv().unwrap() {
            Input::Disconnected => return Err(SourceError::NotRunning),
            Input::Gap => {
                self.loss.read.bridge += 1;
                self.loss.live = self.loss.read;
                block.copy_from_slice(&self.signal);
            }
            Input::Quiet => block.fill(Complex::default()),
            Input::Upper => block.copy_from_slice(&self.signal),
            Input::Burst => {
                let (chunks, _) = output.as_chunks_mut::<READ_LEN>();
                let written = chunks.len() * READ_LEN;
                for chunk in chunks {
                    chunk.copy_from_slice(&self.signal);
                }
                return Ok(ReadOutcome::from_count(written));
            }
            Input::Lower => {
                for (dst, src) in block.iter_mut().zip(&self.signal) {
                    *dst = src.conj();
                }
            }
        }
        Ok(ReadOutcome::from_count(READ_LEN))
    }
}

struct Rig {
    state: DspState,
    fft: SharedFftBuffer,
    tx: mpsc::Sender<DspToUi>,
    ui: mpsc::Receiver<DspToUi>,
    input: mpsc::Sender<Input>,
    tunes: mpsc::Receiver<f64>,
    reject: mpsc::Sender<SourceError>,
}

struct Output {
    events: mpsc::Receiver<ClusterEvent>,
    speech: mpsc::Receiver<ClusterSpeech>,
}

impl Output {
    fn assert_rejected(&self) {
        assert!(matches!(
            self.events.try_recv(),
            Ok(ClusterEvent::Rejected(_))
        ));
        assert!(matches!(
            self.events.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(matches!(
            self.speech.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}

impl Rig {
    fn new(failure: Option<SourceError>) -> Self {
        Self::with_receiver(failure, |receiver| Box::new(receiver))
    }

    fn with_receiver(
        failure: Option<SourceError>,
        wrap: impl FnOnce(LocalReceiver) -> Box<dyn Source>,
    ) -> Self {
        let rig = Self::live(wrap);
        if let Some(error) = failure {
            rig.reject.send(error).unwrap();
        }
        rig
    }

    fn live(wrap: impl FnOnce(LocalReceiver) -> Box<dyn Source>) -> Self {
        let (tx, ui) = mpsc::channel();
        let (input, rx) = mpsc::channel();
        let (log, tunes) = mpsc::channel();
        let (reject, failures) = mpsc::channel();
        let mut state = DspState::new(tx.clone()).unwrap();
        state.source = Some(wrap(LocalReceiver {
            deferred: None,
            confirm: None,
            bands: &[TUNER_BAND],
            signal: upper_iq(),
            rates: [f64::from(RATE)],
            input: rx,
            tunes: log,
            failures,
            loss: IqLossSnapshot::default(),
        }));
        state.source_id = SourceSelectionId(7);
        state.source_type = SourceType::Airspy;
        state.sample_rate = f64::from(RATE);
        state.center_freq = f64::from(CENTER);
        state.vfo_offset = MANUAL_OFFSET;
        state.frontend = IqFrontend::new(
            state.sample_rate,
            1,
            DEFAULT_FFT_SIZE,
            FftWindow::Nuttall,
            true,
        )
        .unwrap();
        state.radio.set_mode(DemodMode::Nfm).unwrap();
        state.bandwidth = BANDWIDTH;
        rebuild_vfo(&mut state).unwrap();
        state.radio.set_squelch(GATE_DB);
        state.radio.set_squelch_enabled(true);
        state.audio_sink_offline = true;
        state.running = true;
        let fft = SharedFftBuffer::new(state.frontend.fft_size());
        Self {
            state,
            fft,
            tx,
            ui,
            input,
            tunes,
            reject,
        }
    }

    fn command(&mut self, cmd: UiToDsp) {
        handle_command(&mut self.state, &self.tx, cmd);
    }

    fn read(&mut self, input: Input) {
        self.input.send(input).unwrap();
        process_iq_block(&mut self.state, &self.tx, &self.fft);
    }

    fn request(&mut self, configure: impl FnOnce(&mut ClusterWindowRequest)) -> Output {
        self.dispatch(None, configure)
    }

    fn dispatch(
        &mut self,
        range: Option<std::ops::RangeInclusive<u64>>,
        configure: impl FnOnce(&mut ClusterWindowRequest),
    ) -> Output {
        let (events, updates) = mpsc::channel();
        let (speech, packets) = mpsc::sync_channel(1);
        let mut request = ClusterWindowRequest {
            source_id: self.state.source_id,
            center_hz: u64::from(CENTER),
            edge_guard_hz: EDGE_GUARD,
            channels: vec![bookmark(-OFFSET), bookmark(OFFSET)],
            priority_interruption: false,
            events,
            speech: Some(speech),
        };
        configure(&mut request);
        let request = Box::new(request);
        self.command(match range {
            None => UiToDsp::StartClusterWindow(request),
            Some(center_range_hz) => UiToDsp::StartClusterScan {
                request,
                center_range_hz,
            },
        });
        Output {
            events: updates,
            speech: packets,
        }
    }

    fn start(&mut self, dwell_only: bool) -> Output {
        let output = self.request(|_| {});
        assert_eq!(
            output.events.try_recv(),
            Ok(ClusterEvent::Started {
                effective_rate_hz: f64::from(RATE),
                dwell_only,
            })
        );
        assert_eq!(self.tunes.try_recv(), Ok(f64::from(CENTER)));
        output
    }

    fn acquire(&mut self, output: &Output, input: Input, index: usize) {
        let owner = (0..MAX_PROBE_READS).find_map(|_| {
            self.read(input);
            // A carrier already present on tune still needs full verification.
            assert!(self.state.audio_buf.iter().all(|s| *s == Stereo::default()));
            assert!(matches!(
                output.speech.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            output.events.try_recv().ok()
        });
        assert_eq!(owner, Some(ClusterEvent::Owner(Some(index))));
    }
}

fn assert_packet(rig: &Rig, packet: &ClusterSpeech, index: usize, slider: f32) {
    assert_eq!(packet.channel_index, index);
    assert_eq!(packet.samples.end - packet.samples.start, READ_LEN as u64);
    assert!(packet.audio.iter().any(|s| s.l.abs() > PCM_FLOOR));
    assert_eq!(packet.audio.len(), rig.state.audio_buf.len());
    let volume = slider * slider;
    for (speaker, raw) in rig.state.audio_buf.iter().zip(&packet.audio) {
        assert_eq!(speaker.l.to_bits(), (raw.l * volume).to_bits());
        assert_eq!(speaker.r.to_bits(), (raw.r * volume).to_bits());
    }
}

#[test]
fn two_offsets_share_one_tune_and_only_confirmed_pcm_reaches_either_consumer() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.command(UiToDsp::SetFftEnabled(false));
    rig.command(UiToDsp::SetVolume(0.5));
    rig.acquire(&out, Input::Upper, 1);
    rig.read(Input::Upper);
    let first = out.speech.try_recv().unwrap();
    assert_packet(&rig, &first, 1, 0.5);
    rig.command(UiToDsp::SetVolume(0.0));
    rig.read(Input::Upper);
    let muted = out.speech.try_recv().unwrap();
    assert_eq!(muted.samples.start, first.samples.end);
    assert_packet(&rig, &muted, 1, 0.0);

    // Wait past the short hang, discarding only the original channel's
    // filter tail. No further speech is allowed after ownership ends.
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Quiet);
        for packet in out.speech.try_iter() {
            assert_eq!(packet.channel_index, 1);
        }
    }
    assert_eq!(
        out.events.try_iter().collect::<Vec<_>>(),
        [ClusterEvent::Owner(None)]
    );
    rig.command(UiToDsp::SetVolume(1.0));
    rig.acquire_fresh_lower(&out);
    rig.read(Input::Lower);
    assert_packet(&rig, &out.speech.try_recv().unwrap(), 0, 1.0);
    assert!(rig.tunes.try_recv().is_err());
    assert!(!rig.ui.try_iter().any(|event| matches!(
        event,
        DspToUi::ScannerActiveChannelChanged { .. } | DspToUi::VfoOffsetAdjusted(_)
    )));
}

#[test]
fn full_speech_queue_leaves_a_detectable_gap_without_stalling_the_speaker() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    for _ in 0..3 {
        rig.read(Input::Upper);
        assert!(rig.state.audio_buf.iter().any(|s| s.l.abs() > PCM_FLOOR));
    }
    let first = out.speech.try_recv().unwrap();
    rig.read(Input::Upper);
    let next = out.speech.try_recv().unwrap();
    assert_eq!(next.samples.start - first.samples.end, 2 * READ_LEN as u64);
    assert_packet(&rig, &next, 1, 1.0);
    drop(out.speech);
    rig.read(Input::Upper);
    assert!(rig.state.audio_buf.iter().any(|s| s.l.abs() > PCM_FLOOR));
    assert!(out.events.try_recv().is_err());
}

#[test]
fn stopping_and_restarting_preserves_the_manual_path_and_rechecks_the_signal() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert_eq!(
        out.events.try_iter().collect::<Vec<_>>(),
        [ClusterEvent::Owner(None), ClusterEvent::Stopped]
    );
    assert!(rig.state.cluster.is_none() && rig.state.running);
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(rig.ui.try_iter().any(|event| matches!(
        event, DspToUi::ScannerStopped(tune)
        if (tune.center_hz - f64::from(CENTER)).abs() < f64::EPSILON
        && (tune.vfo_hz - MANUAL_OFFSET).abs() < f64::EPSILON
    )));
    let next = rig.start(false);
    rig.read(Input::Upper);
    assert!(next.events.try_recv().is_err());
    rig.acquire(&next, Input::Upper, 1);
    rig.read(Input::Upper);
    assert_packet(&rig, &next.speech.try_recv().unwrap(), 1, 1.0);
}

#[test]
fn disabled_squelch_only_dwells_on_a_continuous_carrier() {
    let mut rig = Rig::new(None);
    rig.state.radio.set_squelch_enabled(false);
    let out = rig.start(true);
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Upper);
        assert!(rig.state.audio_buf.iter().all(|s| *s == Stereo::default()));
    }
    assert_eq!(rig.state.audio_buf.len(), AUDIO_READ_FRAMES);
    assert!(matches!(
        out.events.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn stale_snapshot_unreachable_member_or_unverified_source_reject_before_tuning() {
    let mut rig = Rig::new(None);
    let mut rejected = vec![
        rig.request(|r| r.source_id = SourceSelectionId(6)),
        rig.request(|r| r.center_hz += 1),
        rig.request(|r| r.channels.push(bookmark(100_000))),
    ];
    rig.state.source_type = SourceType::RtlTcp;
    rejected.push(rig.request(|_| {}));
    rig.state.source_type = SourceType::Airspy;
    rig.state.sample_rate *= 2.0;
    rejected.push(rig.request(|_| {}));
    for out in rejected {
        out.assert_rejected();
    }
    assert!(rig.state.cluster.is_none() && rig.state.running);
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn hardware_rejection_does_not_announce_a_session_and_failed_rollback_stops_reception() {
    for (failure, running) in [
        (SourceError::TuneFailed("rejected".into()), true),
        (
            SourceError::TuneRestoreFailed {
                tune: "rejected".into(),
                restore: "lost".into(),
            },
            false,
        ),
    ] {
        let mut rig = Rig::new(Some(failure));
        let out = rig.request(|_| {});
        out.assert_rejected();
        assert_eq!(rig.tunes.try_recv(), Ok(f64::from(CENTER)));
        assert!(rig.state.cluster.is_none());
        assert_eq!(rig.state.running, running);
        assert_eq!(rig.state.source.is_some(), running);
    }
}

#[test]
fn source_loss_or_iq_gap_retires_the_owner_before_any_further_speech() {
    for input in [Input::Disconnected, Input::Gap] {
        let mut rig = Rig::new(None);
        let out = rig.start(false);
        rig.acquire(&out, Input::Upper, 1);
        rig.read(input);
        assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Owner(None)));
        if matches!(input, Input::Gap) {
            assert!(matches!(out.events.try_recv(), Ok(ClusterEvent::Failed(_))));
            assert!(rig.state.running);
        } else {
            assert_eq!(out.events.try_recv(), Ok(ClusterEvent::Stopped));
            assert!(!rig.state.running);
        }
        assert!(rig.state.cluster.is_none());
        assert!(matches!(
            out.speech.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
}

#[test]
fn disconnected_owner_queue_blocks_later_audio_in_the_same_read() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    drop(out.events);
    // A single large input block can contain confirmation as well
    // as several intervals of speech for the newly selected channel.
    for _ in 0..MAX_PROBE_READS {
        rig.read(Input::Burst);
        if rig.state.cluster.is_none() {
            break;
        }
    }
    assert!(rig.state.cluster.is_none());
    assert!(matches!(
        out.speech.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn an_active_audio_tap_or_incompatible_filter_prevents_cluster_takeover() {
    let mut rig = Rig::new(None);
    let (tx, _audio) = mpsc::sync_channel(1);
    rig.command(UiToDsp::EnableAudioTap(tx));
    rig.request(|_| {}).assert_rejected();
    assert!(rig.state.audio_tap_tx.is_some());
    rig.command(UiToDsp::DisableAudioTap);
    rig.command(UiToDsp::SetFmIfNrEnabled(true));
    rig.request(|_| {}).assert_rejected();
    assert!(rig.tunes.try_recv().is_err());
}

#[test]
fn another_scan_request_cannot_take_over_but_a_gate_edit_ends_the_window() {
    let mut rig = Rig::new(None);
    let out = rig.start(false);
    rig.request(|_| {}).assert_rejected();
    rig.acquire(&out, Input::Upper, 1);
    rig.command(UiToDsp::SetSquelchEnabled(false));
    assert_eq!(
        out.events.try_iter().collect::<Vec<_>>(),
        [ClusterEvent::Owner(None), ClusterEvent::Stopped]
    );
    assert!(rig.state.cluster.is_none());
    assert!(!rig.state.radio.if_chain().squelch_enabled());
    assert!(rig.tunes.try_recv().is_err());
}
