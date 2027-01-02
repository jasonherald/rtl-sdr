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
mod parked_rate;
use bookmarks::bookmark;
mod handoffs;
mod health;
mod range;
pub(super) mod refused;
mod rotation;
mod rtl;
mod scan_lines;
mod scan_log;
mod session;
mod squelch_settings;
pub(super) mod unplugged;
mod voice_choice;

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
/// Why an Airspy and an RTL-SDR refuse a tune, in the order of `receivers`.
const HOP_CAUSES: [&str; 2] = ["147.000 MHz: endpoint stalled", "USB error: Pipe error"];

/// Far below a call, and above what counts as no samples.
const NOISE_PEAK: f32 = 1e-3;
// A linear congruential generator, so that the noise is the same in each run.
const NOISE_MULTIPLIER: u32 = 1_664_525;
const NOISE_INCREMENT: u32 = 1_013_904_223;
const I16_FULL_SCALE: f32 = 32_768.0;

#[derive(Clone, Copy)]
enum Input {
    Upper,
    Burst,
    Lower,
    Both,
    Quiet,
    Noise,
    Gap,
    Disconnected,
    End,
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
    /// The state of the generator for `Input::Noise`.
    noise: u32,
    rates: [f64; 1],
    input: mpsc::Receiver<Input>,
    tunes: mpsc::Sender<f64>,
    failures: mpsc::Receiver<SourceError>,
    loss: IqLossSnapshot,
    /// Hardware center of the current RX run.
    tuned: f64,
}

impl LocalReceiver {
    /// A new RX run. The Airspy adapter starts one for a tune to another
    /// frequency and for every fresh tune, with its read marker at the loss
    /// the session has already counted.
    fn restart(&mut self) {
        self.loss.read = self.loss.live;
    }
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
        self.failures.try_recv().map_or(Ok(()), Err)?;
        if hz.to_bits() != self.tuned.to_bits() {
            self.tuned = hz;
            self.restart();
        }
        Ok(())
    }
    fn tune_fresh(&mut self, hz: f64) -> Result<(), SourceError> {
        self.tune_now(hz)?;
        // Blocks dropped unread keep what they lost in the session's total.
        let dropped = self
            .input
            .try_iter()
            .filter(|input| matches!(input, Input::Gap));
        self.loss.live.bridge += dropped.count() as u64;
        self.restart();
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
        let input = self.input.try_recv().unwrap();
        if !matches!(input, Input::Disconnected | Input::End) {
            // A nonempty read shows the loss counted before its samples.
            self.loss.live.bridge += u64::from(matches!(input, Input::Gap));
            self.loss.read = self.loss.live;
        }
        let block = &mut output[..READ_LEN];
        match input {
            Input::Disconnected => return Err(SourceError::NotRunning),
            Input::End => return Ok(ReadOutcome::EndOfStream),
            Input::Quiet => block.fill(Complex::default()),
            Input::Noise => block.fill_with(|| {
                let mut part = || {
                    let next = self.noise.wrapping_mul(NOISE_MULTIPLIER);
                    self.noise = next.wrapping_add(NOISE_INCREMENT);
                    let [a, b, ..] = self.noise.to_be_bytes();
                    f32::from(i16::from_be_bytes([a, b])) / I16_FULL_SCALE * NOISE_PEAK
                };
                Complex::new(part(), part())
            }),
            Input::Upper | Input::Gap => block.copy_from_slice(&self.signal),
            Input::Both => {
                for (dst, src) in block.iter_mut().zip(&self.signal) {
                    *dst = (*src + src.conj()) * 0.5;
                }
            }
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
    fn set_gain_profile(&mut self, _manual: bool, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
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
            noise: 1,
            rates: [f64::from(RATE)],
            input: rx,
            tunes: log,
            failures,
            loss: IqLossSnapshot::default(),
            tuned: f64::from(CENTER),
        }));
        state.source_id = SourceSelectionId(7);
        state.source_type = SourceType::Airspy;
        state.sample_rate = f64::from(RATE);
        state.center_freq = f64::from(CENTER);
        state.channel.vfo_offset = MANUAL_OFFSET;
        state.frontend = IqFrontend::new(
            state.sample_rate,
            1,
            DEFAULT_FFT_SIZE,
            FftWindow::Nuttall,
            true,
        )
        .unwrap();
        state.radio.set_mode(DemodMode::Nfm).unwrap();
        state.channel.bandwidth = BANDWIDTH;
        rebuild_vfo(&mut state).unwrap();
        state.radio.set_squelch(GATE_DB);
        state.radio.set_squelch_enabled(true);
        state.sink.offline = true;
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
            assert!(
                self.state
                    .bufs
                    .audio
                    .iter()
                    .all(|s| *s == Stereo::default())
            );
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
    assert_eq!(packet.audio.len(), rig.state.bufs.audio.len());
    let volume = slider * slider;
    for (speaker, raw) in rig.state.bufs.audio.iter().zip(&packet.audio) {
        assert_eq!(speaker.l.to_bits(), (raw.l * volume).to_bits());
        assert_eq!(speaker.r.to_bits(), (raw.r * volume).to_bits());
    }
}
