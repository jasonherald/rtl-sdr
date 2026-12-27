//! Replay one settled capture through the real NFM path for each probe.

use sdr_dsp::channel::RxVfo;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::RadioModule;
use sdr_radio::af_chain::CtcssMode;
use sdr_scanner::cluster::{
    ClusterDetector, ClusterLimits, ClusterSelector, GateReport, plan_clusters,
};
use sdr_scanner::{ChannelKey, DEFAULT_DWELL_MS, DEFAULT_HANG_MS, ScannerChannel};
use sdr_types::{Complex, DemodMode, Stereo};
use std::f32::consts::TAU;
use std::ops::RangeInclusive;

const CENTER: u64 = 146_000_000;
const PER_MS: u16 = 200;
const RATE: u32 = PER_MS as u32 * 1_000;
const OFFSET: u16 = 25_000;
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

fn channel(name: &str) -> ScannerChannel {
    ScannerChannel {
        key: ChannelKey {
            name: name.into(),
            frequency_hz: CENTER + u64::from(OFFSET),
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: DEFAULT_DWELL_MS,
        hang_ms: DEFAULT_HANG_MS,
    }
}

fn recording(audio_hz: f32, seconds: usize) -> Vec<Complex> {
    let step = TAU / (1_000.0 * f32::from(PER_MS));
    let (mut phase, mut audio, mut tone) = (0.0_f32, 0.0_f32, 0.0_f32);
    (0..RATE as usize * seconds)
        .map(|_| {
            let hz = f32::from(OFFSET) + 1_500.0 * audio.sin() + 350.0 * tone.sin();
            phase = (phase + hz * step) % TAU;
            audio = (audio + audio_hz * step) % TAU;
            tone = (tone + 100.0 * step) % TAU;
            let (q, i) = phase.sin_cos();
            Complex::new(i, q) * 0.4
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
        let mut radio = RadioModule::new(48_000.0).expect("audio");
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
        self.audio[..n].iter().any(|s| s.l.abs() > 1e-3)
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
    muted_while_owned: u64,
    advanced: bool,
}

impl Trace {
    fn assert_rejected(&self) {
        assert_eq!(self.owners, []);
        assert_eq!(self.audible, []);
        assert!(self.advanced);
    }

    fn assert_confirmed(&self, index: usize, expected_ms: RangeInclusive<u64>) {
        assert_eq!(self.owners, [index]);
        assert_eq!(self.audible, [index]);
        assert!(!self.advanced);
        let first_ms = self.first_audio.expect("confirmed call") / u64::from(PER_MS);
        assert!(
            expected_ms.contains(&first_ms),
            "first audio at {first_ms} ms, {self:?}"
        );
        eprintln!("First audio for bookmark {index} at {first_ms} ms");
    }
}

fn window(
    channels: &[ScannerChannel],
    device_voice: VoiceSquelchMode,
) -> (ClusterDetector, ClusterSelector) {
    let limits = ClusterLimits {
        capture_rate_hz: RATE,
        edge_guard_hz: 10_000,
        vfo_span_hz: RATE,
        min_center_hz: CENTER,
        max_center_hz: CENTER,
    };
    let plan = plan_clusters(channels, limits).expect("fixed capture");
    assert_eq!(plan.len(), 1);
    let detector =
        ClusterDetector::new(channels, &plan[0], CENTER, f64::from(RATE)).expect("detector");
    let selector =
        ClusterSelector::new(channels, &plan[0], f64::from(RATE), device_voice).expect("selector");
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
            let gates = path.as_mut().map(|(index, path)| {
                if path.push(&iq[previous..end]) {
                    trace.pcm.push(*index);
                }
                if path.radio.if_chain().squelch_open() {
                    trace.if_open.push(*index);
                }
                GateReport::from_radio(*index, &path.radio)
            });
            let choice = selector
                .update(end_sample, activity, gates)
                .expect("valid frame");
            if choice.owner.is_some() && choice.audible.is_none() {
                assert!(interrupt, "continuous call muted without a priority probe");
                trace.muted_while_owned += u64::try_from(end - previous).expect("short block");
            }
            previous = end;
            trace.advanced |= choice.advance;
            trace.owners.extend(choice.owner);
            let selected = path.as_ref().map(|(i, _)| *i);
            if let Some(index) = choice.audible {
                assert_eq!(choice.owner, Some(index));
                assert_eq!(selected, Some(index));
                trace.audible.push(index);
                trace.first_audio.get_or_insert(end_sample);
            }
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
    let mut normal = channel("matching tone");
    normal.ctcss = Some(CtcssMode::Tone(100.0));
    let mut priority = channel("wrong tone");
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
    let mut ch = channel("voice gate");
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
    let channels = [channel("inherit")];
    let allowed = replay(&channels, &recording(950.0, 1), receiver);
    assert_eq!(allowed.pcm, [0]);
    allowed.assert_confirmed(0, 130..=170);

    let iq = recording(5_200.0, 1);
    let inherited = replay(&channels, &iq, receiver);
    assert_eq!(inherited.if_open, [0]);
    assert_eq!(inherited.pcm, []);
    inherited.assert_rejected();

    let mut bypass = channel("bypass");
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
    let trace = replay(&[channel("weak")], &recording(950.0, 1), receiver);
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
    let trace = replay(&[channel("no gate")], &recording(950.0, 1), receiver);
    assert_eq!(trace.pcm, [0]);
    trace.assert_rejected();
}

#[test]
fn auto_squelch_must_finish_warming_before_a_carrier_can_confirm() {
    let receiver = Receiver {
        squelch: Squelch::Auto,
        ..MANUAL
    };
    let channels = [channel("auto")];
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
    let normal = channel("original");
    let mut priority = channel("late priority");
    priority.key.frequency_hz = CENTER - u64::from(OFFSET);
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
