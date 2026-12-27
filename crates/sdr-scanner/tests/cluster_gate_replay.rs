//! Replay one settled capture through the real NFM path for each probe.

mod common;
use common::{CENTER, channel};
use sdr_dsp::channel::RxVfo;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::RadioModule;
use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::ScannerChannel;
use sdr_scanner::cluster::{
    ClusterDetector, ClusterLimits, ClusterSelector, GateReport, Selection, plan_clusters,
};
use sdr_types::{Complex, Stereo};
use std::f32::consts::TAU;
use std::ops::RangeInclusive;

const PER_MS: u16 = 200;
const RATE: u32 = PER_MS as u32 * 1_000;
const OFFSET: u16 = 25_000;
const TONE_HZ: f32 = 100.0;
const VOICE_DEVIATION_HZ: f32 = 1_500.0;
const TONE_DEVIATION_HZ: f32 = 350.0;
const IQ_AMPLITUDE: f32 = 0.4;
const AUDIO_RATE_HZ: f64 = 48_000.0;
const PCM_CUTOFF: f32 = 1e-3;
const EDGE_GUARD_HZ: u32 = 10_000;
const SNR: VoiceSquelchMode = VoiceSquelchMode::Snr { threshold_db: 6.0 };

#[derive(Clone, Copy)]
enum Squelch {
    Disabled,
    Manual(f32),
    Auto,
}

#[derive(Clone, Copy)]
struct Receiver {
    squelch: Squelch,
    voice: VoiceSquelchMode,
}

const MANUAL: Receiver = Receiver {
    squelch: Squelch::Manual(-40.0),
    voice: VoiceSquelchMode::Off,
};

fn recording(audio_hz: f32, seconds: usize) -> Vec<Complex> {
    let step = TAU / (1_000.0 * f32::from(PER_MS));
    let (mut phase, mut audio, mut tone) = (0.0_f32, 0.0_f32, 0.0_f32);
    (0..RATE as usize * seconds)
        .map(|_| {
            let hz = f32::from(OFFSET)
                + VOICE_DEVIATION_HZ * audio.sin()
                + TONE_DEVIATION_HZ * tone.sin();
            phase = (phase + hz * step) % TAU;
            audio = (audio + audio_hz * step) % TAU;
            tone = (tone + TONE_HZ * step) % TAU;
            let (q, i) = phase.sin_cos();
            Complex::new(i, q) * IQ_AMPLITUDE
        })
        .collect()
}

struct Path {
    vfo: RxVfo,
    radio: RadioModule,
    baseband: Vec<Complex>,
    audio: Vec<Stereo>,
}

impl Path {
    fn new(ch: &ScannerChannel, receiver: Receiver) -> Self {
        let mut radio = RadioModule::new(AUDIO_RATE_HZ).expect("audio");
        radio.set_mode(ch.demod_mode).expect("NFM");
        let if_rate = radio.demod_config().if_sample_rate;
        radio.set_input_sample_rate(if_rate).expect("IF rate");
        radio.set_bandwidth(ch.bandwidth);
        if let Squelch::Manual(level) = receiver.squelch {
            radio.set_squelch(level);
        }
        radio.set_squelch_enabled(matches!(receiver.squelch, Squelch::Manual(_)));
        radio.set_auto_squelch_enabled(matches!(receiver.squelch, Squelch::Auto));
        radio
            .set_ctcss_mode(ch.ctcss.unwrap_or(CtcssMode::Off))
            .expect("CTCSS");
        radio
            .set_voice_squelch_mode(ch.voice_squelch.unwrap_or(receiver.voice))
            .expect("voice");
        let offset =
            i32::try_from(i128::from(ch.key.frequency_hz) - i128::from(CENTER)).expect("in window");
        let vfo =
            RxVfo::new(f64::from(RATE), if_rate, ch.bandwidth, f64::from(offset)).expect("VFO");
        Self {
            vfo,
            radio,
            baseband: Vec::new(),
            audio: Vec::new(),
        }
    }

    fn report(&mut self, index: usize, iq: &[Complex], trace: &mut Trace) -> GateReport {
        if self.push(iq) {
            trace.pcm.push(index);
        }
        if self.radio.if_chain().squelch_open() {
            trace.if_open.push(index);
        }
        GateReport::from_radio(index, &self.radio)
    }

    fn push(&mut self, iq: &[Complex]) -> bool {
        self.baseband.resize(iq.len(), Complex::default());
        let n = self
            .vfo
            .process(iq, &mut self.baseband)
            .expect("downconvert");
        self.audio
            .resize(self.radio.max_output_samples(n), Stereo::default());
        let n = self
            .radio
            .process(&self.baseband[..n], &mut self.audio)
            .expect("demod");
        self.audio[..n].iter().any(|s| s.l.abs() > PCM_CUTOFF)
    }
}

#[derive(Default, Debug)]
struct Trace {
    probes: Vec<usize>,
    if_open: Vec<usize>,
    pcm: Vec<usize>,
    owners: Vec<usize>,
    audible: Vec<usize>,
    first_audio: Option<u64>,
    mute_start: Option<u64>,
    muted_while_owned: u64,
    advanced: bool,
}

impl Trace {
    fn observe(
        &mut self,
        choice: Selection,
        selected: Option<usize>,
        end_sample: u64,
        interrupt: bool,
    ) {
        self.advanced |= choice.advance;
        self.owners.extend(choice.owner);
        if choice.owner.is_some() && choice.audible.is_none() {
            assert!(interrupt, "continuous call muted without a priority probe");
            self.mute_start.get_or_insert(end_sample);
        } else if let Some(start) = self.mute_start.take() {
            self.muted_while_owned += end_sample - start;
        }
        if let Some(index) = choice.audible {
            assert_eq!(choice.owner, Some(index));
            assert_eq!(selected, Some(index));
            self.audible.push(index);
            self.first_audio.get_or_insert(end_sample);
        }
    }

    fn assert_rejected(&self) {
        assert_eq!(self.owners, []);
        assert_eq!(self.audible, []);
        assert!(self.advanced);
    }

    fn assert_confirmed(&self, index: usize, expected_ms: RangeInclusive<u64>) {
        assert_eq!(self.owners, [index]);
        assert_eq!(self.audible, [index]);
        assert!(!self.advanced);
        assert_eq!(self.mute_start, None, "still muted at end of the capture");
        let first_ms = self.first_audio.expect("confirmed call") / u64::from(PER_MS);
        assert!(
            expected_ms.contains(&first_ms),
            "first audio at {first_ms} ms, {self:?}"
        );
    }
}

fn window(
    channels: &[ScannerChannel],
    device_voice: VoiceSquelchMode,
) -> (ClusterDetector, ClusterSelector) {
    let limits = ClusterLimits {
        capture_rate_hz: RATE,
        edge_guard_hz: EDGE_GUARD_HZ,
        vfo_span_hz: RATE,
        min_center_hz: CENTER,
        max_center_hz: CENTER,
    };
    let plan = plan_clusters(channels, limits).expect("fixed capture");
    assert_eq!(plan.len(), 1);
    let detector =
        ClusterDetector::new(channels, &plan[0], CENTER, f64::from(RATE)).expect("detector");
    let selector = ClusterSelector::new(channels, &detector, device_voice).expect("selector");
    (detector, selector)
}

fn replay(channels: &[ScannerChannel], iq: &[Complex], receiver: Receiver) -> Trace {
    replay_with_policy(channels, iq, receiver, false)
}

fn replay_with_policy(
    channels: &[ScannerChannel],
    iq: &[Complex],
    receiver: Receiver,
    interrupt: bool,
) -> Trace {
    let (mut detector, selector) = window(channels, receiver.voice);
    let mut selector = selector.with_priority_interruption(interrupt);
    let mut trace = Trace::default();
    let mut path: Option<(usize, Path)> = None;
    let mut previous = 0;
    detector
        .push(iq, |end_sample, activity| {
            // Only the path selected at the previous look receives these samples.
            let end = usize::try_from(end_sample).expect("short replay");
            let gates = path
                .as_mut()
                .map(|(index, path)| path.report(*index, &iq[previous..end], &mut trace));
            let choice = selector
                .update(end_sample, activity, gates)
                .expect("valid frame");
            previous = end;
            let selected = path.as_ref().map(|(i, _)| *i);
            trace.observe(choice, selected, end_sample, interrupt);
            if choice.selected != selected {
                path = choice.selected.map(|index| {
                    trace.probes.push(index);
                    (index, Path::new(&channels[index], receiver))
                });
            }
        })
        .expect("valid capture");
    trace.if_open.dedup();
    trace.pcm.dedup();
    trace.owners.dedup();
    trace.audible.dedup();
    trace
}

#[test]
fn wrong_priority_tone_yields_to_the_matching_bookmark_on_the_same_carrier() {
    let mut normal = channel("matching tone", OFFSET);
    normal.ctcss = Some(CtcssMode::Tone(TONE_HZ));
    let mut priority = channel("wrong tone", OFFSET);
    priority.ctcss = Some(CtcssMode::Tone(123.0));
    priority.priority = 1;

    let trace = replay(&[normal, priority], &recording(950.0, 4), MANUAL);
    assert_eq!(trace.probes, [1, 0]);
    assert_eq!(trace.if_open, [1, 0]);
    assert_eq!(trace.pcm, [0]);
    // Budget roughly 1.73 s for the wrong tone, then three 400 ms windows
    // for the matching tone. Allow for detector and block alignment.
    trace.assert_confirmed(0, 2_930..=3_000);
}

#[test]
fn voice_squelch_distinguishes_speech_band_from_high_frequency_modulation() {
    let mut ch = channel("voice gate", OFFSET);
    ch.voice_squelch = Some(SNR);
    let channels = [ch];
    let high = replay(&channels, &recording(5_200.0, 1), MANUAL);
    assert_eq!(high.if_open, [0]);
    assert_eq!(high.pcm, []);
    high.assert_rejected();

    let voice = replay(&channels, &recording(950.0, 1), MANUAL);
    assert_eq!(voice.if_open, [0]);
    assert_eq!(voice.pcm, [0]);
    voice.assert_confirmed(0, 130..=170);
}

#[test]
fn absent_voice_override_inherits_receiver_gate_and_explicit_off_bypasses_it() {
    let receiver = Receiver {
        voice: SNR,
        ..MANUAL
    };
    let channels = [channel("inherit", OFFSET)];
    let allowed = replay(&channels, &recording(950.0, 1), receiver);
    assert_eq!(allowed.pcm, [0]);
    allowed.assert_confirmed(0, 130..=170);

    let iq = recording(5_200.0, 1);
    let inherited = replay(&channels, &iq, receiver);
    assert_eq!(inherited.if_open, [0]);
    assert_eq!(inherited.pcm, []);
    inherited.assert_rejected();

    let mut bypass = channel("bypass", OFFSET);
    bypass.voice_squelch = Some(VoiceSquelchMode::Off);
    let off = replay(&[bypass], &iq, receiver);
    off.assert_confirmed(0, 130..=170);
}

#[test]
fn a_detector_nomination_below_manual_squelch_cannot_claim_audio() {
    let receiver = Receiver {
        squelch: Squelch::Manual(-3.0),
        ..MANUAL
    };
    let trace = replay(&[channel("weak", OFFSET)], &recording(950.0, 1), receiver);
    assert_eq!(trace.probes, [0]);
    assert_eq!(trace.if_open, []);
    trace.assert_rejected();
}

#[test]
fn disabled_squelch_cannot_claim_audio_even_when_the_demodulator_passes_pcm() {
    let receiver = Receiver {
        squelch: Squelch::Disabled,
        ..MANUAL
    };
    let trace = replay(
        &[channel("no gate", OFFSET)],
        &recording(950.0, 1),
        receiver,
    );
    assert_eq!(trace.pcm, [0]);
    trace.assert_rejected();
}

#[test]
fn auto_squelch_must_finish_warming_before_a_carrier_can_confirm() {
    let receiver = Receiver {
        squelch: Squelch::Auto,
        ..MANUAL
    };
    let channels = [channel("auto", OFFSET)];
    let mut iq = recording(950.0, 1);
    // Automatic squelch passes the first fifty 10 ms blocks unconditionally.
    let strong = replay(&channels, &iq, receiver);
    strong.assert_confirmed(0, 510..=550);

    // The detector still sees this much weaker carrier above its background.
    // At this level the settled automatic IF gate stays shut.
    for sample in &mut iq {
        *sample *= 1e-5;
    }
    let weak = replay(&channels, &iq, receiver);
    assert_eq!(weak.if_open, [0]);
    assert_eq!(weak.pcm, [0]);
    weak.assert_rejected();
}

#[test]
fn wrong_tone_priority_gap_is_opt_in_and_includes_reacquisition() {
    let normal = channel("original", OFFSET);
    let mut priority = channel("late priority", -i32::from(OFFSET));
    priority.priority = 1;
    priority.ctcss = Some(CtcssMode::Tone(123.0));
    let channels = [normal, priority];
    // A second 100 Hz transmission appears 1 s later, on the opposite
    // side of the same fixed capture. Both last until the end of replay.
    let mut iq = recording(950.0, 4);
    for (sample, late) in iq[RATE as usize..].iter_mut().zip(recording(750.0, 3)) {
        *sample += late.conj();
    }
    let uninterrupted = replay(&channels, &iq, MANUAL);
    assert_eq!(uninterrupted.probes, [0]);
    uninterrupted.assert_confirmed(0, 130..=170);

    let checked = replay_with_policy(&channels, &iq, MANUAL, true);
    assert_eq!(checked.probes, [0, 1, 0]);
    assert_eq!(checked.if_open, [0, 1, 0]);
    checked.assert_confirmed(0, 130..=170);
    // 1.73 s tone budget plus 130 ms for the returning open carrier.
    assert_eq!(checked.muted_while_owned, 1_860 * u64::from(PER_MS));
}

#[test]
fn narrow_member_extends_auto_calibration_for_the_whole_window() {
    let mut narrow = channel("quiet narrow neighbor", -i32::from(OFFSET));
    narrow.bandwidth = sdr_types::NFM_MIN_BANDWIDTH;
    let channels = [channel("normal", OFFSET), narrow];
    let receiver = Receiver {
        squelch: Squelch::Auto,
        ..MANUAL
    };
    // The narrow neighbor needs 4096 samples per detector frame. Even
    // the normal bookmark now takes 51 * 20.48 ms to reach readiness.
    let trace = replay(&channels, &recording(950.0, 2), receiver);
    assert_eq!(trace.probes, [0]);
    trace.assert_confirmed(0, 1_080..=1_100);
}
