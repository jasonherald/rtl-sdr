//! Where a call begins to read as static, after the channel filter of its
//! mode (#1246). These tests say what the code does, not what it should do.
use super::calibration::Background;
use super::*;
use crate::channel::RxVfo;
use std::f32::consts::TAU;

const SEEDS: [u32; 3] = [0x452f_3d90, 0x1234_5678, 0x0bad_cafe];
const QUIET_DB: f32 = -60.0;
const BLOCKS_PER_SECOND: usize = 50;
/// What is played again and again. Every tone here fits into it.
const LOOP_SECONDS: u16 = 4;
const MINUTE: usize = 60;

#[derive(Clone, Copy)]
struct Mode {
    rate_hz: u16,
    bandwidth_hz: f64,
}

const NFM: Mode = Mode {
    rate_hz: 50_000,
    bandwidth_hz: 12_500.0,
};
const AM: Mode = Mode {
    rate_hz: 15_000,
    bandwidth_hz: 10_000.0,
};

impl Mode {
    /// Through the channel filter, at a mean amplitude of one.
    fn receive(self, mut air: Vec<Complex>, bandwidth_hz: f64) -> Vec<Complex> {
        let rate = f64::from(self.rate_hz);
        // The filter starts on the end of the loop.
        let tail = air[air.len() - usize::from(self.rate_hz) / 10..].to_vec();
        let lead = tail.len();
        air.splice(0..0, tail);
        let mut filter = RxVfo::new(rate, rate, bandwidth_hz, 0.0).unwrap();
        let mut out = vec![Complex::default(); air.len() + 16];
        let count = filter.process(&air, &mut out).unwrap();
        assert_eq!(count, air.len());
        let mut heard = out[lead..count].to_vec();
        let mean = heard.iter().map(|s| s.amplitude()).sum::<f32>() / heard.len() as f32;
        for sample in &mut heard {
            *sample *= 1.0 / mean;
        }
        heard
    }

    fn noise(self, seed: u32, bandwidth_hz: f64) -> Vec<Complex> {
        let mut noise =
            vec![Complex::default(); usize::from(LOOP_SECONDS) * usize::from(self.rate_hz)];
        Background::from_seed(seed).fill(&mut noise, 0.0);
        self.receive(noise, bandwidth_hz)
    }

    /// A signal by its time in seconds.
    fn signal(self, at: impl FnMut(f32) -> Complex) -> Vec<Complex> {
        let rate_hz = self.rate_hz;
        let times = (0..LOOP_SECONDS).flat_map(|second| {
            (0..rate_hz).map(move |n| f32::from(second) + f32::from(n) / f32::from(rate_hz))
        });
        self.receive(times.map(at).collect(), self.bandwidth_hz)
    }

    /// For how many seconds of a minute the gate is open on a call at this
    /// level above the background. It starts louder, to open the gate.
    fn heard(self, signal: &[Complex], seed: u32, above_db: f32) -> f64 {
        const OPENING_DB: f32 = 15.0;
        const START_SECONDS: usize = 10;
        let noise = self.noise(seed, self.bandwidth_hz);
        let amplitude = |db: f32| 10_f32.powf((QUIET_DB + db) / 20.0);
        let mut gate = PowerSquelch::new(0.0, SampleRate::new(self.rate_hz.into()).unwrap());
        gate.set_auto_squelch(true);
        gate.set_carrier_expected(true);
        let len = usize::from(self.rate_hz) / BLOCKS_PER_SECOND;
        let mut output = vec![Complex::default(); len];
        let mut open = 0;
        let mut air = noise.iter().cycle().zip(signal.iter().cycle());
        for (seconds, level) in [
            (START_SECONDS, 0.0),
            (1, amplitude(OPENING_DB)),
            (MINUTE, amplitude(above_db)),
        ] {
            open = 0;
            for _ in 0..seconds * BLOCKS_PER_SECOND {
                let block: Vec<Complex> = air
                    .by_ref()
                    .take(len)
                    .map(|(&noise, &signal)| noise * amplitude(0.0) + signal * level)
                    .collect();
                gate.process(&block, &mut output).unwrap();
                open += usize::from(gate.is_open());
            }
        }
        open as f64 / BLOCKS_PER_SECOND as f64
    }
}

fn from_polar(amplitude: f32, phase: f32) -> Complex {
    let (sin, cos) = phase.sin_cos();
    Complex::new(amplitude * cos, amplitude * sin)
}

const FM_DEVIATION_HZ: f32 = 2_500.0;

/// A tone of 1 kHz without a pause.
fn fm_tone() -> Vec<Complex> {
    const TONE_HZ: f32 = 1_000.0;
    NFM.signal(|t| from_polar(1.0, FM_DEVIATION_HZ / TONE_HZ * (TAU * TONE_HZ * t).sin()))
}

/// Noise up to 3 kHz without a pause, whose peaks have the full deviation.
fn fm_noise_audio() -> Vec<Complex> {
    const AUDIO_BANDWIDTH_HZ: f64 = 6_000.0;
    let audio = NFM.noise(1, AUDIO_BANDWIDTH_HZ);
    let peak = audio.iter().map(|s| s.re.abs()).fold(0.0, f32::max);
    let step = TAU * FM_DEVIATION_HZ / f32::from(NFM.rate_hz) / peak;
    let mut phase = 0.0;
    let mut audio = audio.iter();
    NFM.signal(|_| {
        phase = (phase + audio.next().unwrap().re * step) % TAU;
        from_polar(1.0, phase)
    })
}

/// A tone at 90 % depth, as loud as `loudness` says from 0 to 1.
///
/// Between the two halves of a 20 ms block it moves on by half a cycle, which
/// is the hardest case: the envelope is low in one half where it is high in
/// the other. With a whole number of cycles, the limit is that of speech.
fn am_tone(loudness: impl Fn(f32) -> f32) -> Vec<Complex> {
    const TONE_HZ: f32 = 1_050.0;
    const DEPTH: f32 = 0.9;
    const OFFSET_HZ: f32 = 137.0;
    AM.signal(|t| {
        let envelope = 1.0 + DEPTH * loudness(t) * (TAU * TONE_HZ * t).sin();
        from_polar(envelope, TAU * OFFSET_HZ * t)
    })
}

/// Three seconds, of which the loud start of the call can be a part.
#[track_caller]
fn assert_closed_as_static(mode: Mode, signal: &[Complex], above_db: f32) {
    for seed in SEEDS {
        let seconds = mode.heard(signal, seed, above_db);
        assert!(
            (2.0..=3.5).contains(&seconds),
            "{above_db} dB: {seconds} s with seed {seed:#x}"
        );
    }
}

#[track_caller]
fn assert_open_for_a_minute(mode: Mode, signal: &[Complex], above_db: f32) {
    for seed in SEEDS {
        let seconds = mode.heard(signal, seed, above_db);
        assert!(
            seconds > MINUTE as f64 - 0.01,
            "{above_db} dB: {seconds} s with seed {seed:#x}"
        );
    }
}

/// The close margin is at 6 dB, so the static test costs next to nothing.
#[test]
fn an_fm_call_without_a_pause_is_static_at_6_db_and_a_call_from_7_db() {
    for signal in [fm_tone(), fm_noise_audio()] {
        assert_closed_as_static(NFM, &signal, 6.0);
        assert_open_for_a_minute(NFM, &signal, 7.0);
        assert_open_for_a_minute(NFM, &signal, 15.0);
    }
}

#[test]
fn an_am_tone_without_a_pause_is_static_at_13_db_and_a_call_from_15_db() {
    let signal = am_tone(|_| 1.0);
    assert_closed_as_static(AM, &signal, 13.0);
    assert_open_for_a_minute(AM, &signal, 15.0);
}

/// Each pause shows the bare carrier. At 6 dB it can also be the close margin
/// that closes the gate, and that is sooner.
#[test]
fn an_am_call_with_pauses_is_closed_at_6_db_and_a_call_from_7_db() {
    let signal = am_tone(|t| (TAU * 1.5 * t).sin().max(0.0));
    for seed in SEEDS {
        let seconds = AM.heard(&signal, seed, 6.0);
        assert!(seconds < 10.0, "{seconds} s with seed {seed:#x}");
    }
    assert_open_for_a_minute(AM, &signal, 7.0);
}
