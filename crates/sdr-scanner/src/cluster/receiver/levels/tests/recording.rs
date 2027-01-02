//! The same in the noise of a real receiver. Give it a recording of this app:
//! 32-bit float stereo IQ at 2.5 MS/s, of half a minute.
//!
//! ```text
//! SDR_CLUSTER_IQ=/path/to/iq.wav cargo test --release -p sdr-scanner --lib \
//!   recording -- --ignored --nocapture --test-threads 1
//! ```
use super::*;
use crate::cluster::{
    AutoStart, ClusterBlock, ClusterConfig, ClusterLimits, ClusterRotation, ClusterSquelch,
    PathState,
};
use std::f64::consts::TAU;
use std::fs::File;
use std::io::{BufReader, Read};

const RATE: u32 = 2_500_000;
const MS: usize = RATE as usize / 1_000;
/// The even part of the capture, without half a channel, and what is beyond
/// it: see `even_span.rs` in `sdr-core`.
const EVEN: i32 = 700_000 - 6_250;
const RASTER: i32 = 25_000;
const LOOK: usize = 10 * MS;
/// A channel is quiet if the detector finds something in so few looks.
const QUIET_PART: f64 = 0.98;
const WORST_DB: f64 = 2.0;

/// The samples of a recording, in order.
struct Recording(BufReader<File>);

impl Recording {
    fn open() -> Self {
        let path = std::env::var_os("SDR_CLUSTER_IQ").expect("SDR_CLUSTER_IQ names a recording");
        let mut file = BufReader::new(File::open(path).expect("a readable recording"));
        let mut word = || {
            let mut bytes = [0; 4];
            file.read_exact(&mut bytes).expect("a WAV header");
            bytes
        };
        word();
        word();
        word();
        loop {
            let (name, size) = (word(), u32::from_le_bytes(word()));
            if &name == b"data" {
                return Self(file);
            }
            let chunk: Vec<_> = (0..size.div_ceil(4)).map(|_| word()).collect();
            if &name == b"fmt " {
                let float_stereo = 3 | 2 << 16;
                assert_eq!(u32::from_le_bytes(chunk[0]), float_stereo);
                assert_eq!(u32::from_le_bytes(chunk[1]), RATE);
            }
        }
    }

    /// The next `count` samples, or fewer at the end.
    fn take(&mut self, count: usize) -> Vec<Complex> {
        let mut bytes = Vec::new();
        let limit = u64::try_from(count * 8).expect("a short piece");
        let read = self.0.by_ref().take(limit).read_to_end(&mut bytes);
        read.expect("a readable recording");
        let floats = bytes.as_chunks::<4>().0.as_chunks::<2>().0;
        let value = |bytes| f32::from_le_bytes(bytes);
        let sample = |&[i, q]: &[[u8; 4]; 2]| Complex::new(value(i), value(q));
        floats.iter().map(sample).collect()
    }
}

fn place(offset: i32) -> u64 {
    CENTER.strict_add_signed(i64::from(offset))
}

/// One channel, by the detector and behind the filter of a path.
struct Watched {
    offset: i32,
    vfo: RxVfo,
    quiet_looks: u32,
    measured: Vec<f64>,
    known: Vec<f64>,
}

impl Watched {
    /// Write a line, and return how far the level was off at most if the
    /// channel was quiet and in the even part.
    fn report(&self, looks: u32) -> Option<f64> {
        let khz = f64::from(self.offset) / 1e3;
        let quiet = f64::from(self.quiet_looks) / f64::from(looks);
        let measured = median(&self.measured);
        let errors: Vec<_> = self.known.iter().map(|db| db - measured).collect();
        if errors.is_empty() {
            eprintln!("{khz:8.1} | {quiet:.2} | {measured:.2} | none");
            return None;
        }
        let least = errors.iter().copied().fold(f64::INFINITY, f64::min);
        let most = errors.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let typical = median(&errors);
        eprintln!("{khz:8.1} | {quiet:.2} | {measured:.2} | {typical:+.2} {least:+.2} {most:+.2}");
        let judged = quiet >= QUIET_PART && self.offset.abs() <= EVEN;
        judged.then(|| least.abs().max(most.abs()))
    }
}

fn median(values: &[f64]) -> f64 {
    let mut values = values.to_vec();
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// All of it: the level that the scan knows after each second, against the
/// median of what a squelch measures in blocks of 10 ms.
#[test]
#[ignore = "needs a recording of a receiver in SDR_CLUSTER_IQ, in a release build"]
fn the_levels_of_quiet_channels_in_a_recording_are_right() {
    let rate = f64::from(RATE);
    // None at the center, which the planner keeps free.
    let offsets = (-38..38).map(|n| n * RASTER + RASTER / 2);
    let new = |offset| Watched {
        offset,
        vfo: RxVfo::new(rate, IF_RATE, 12_500.0, f64::from(offset)).expect("a filter"),
        quiet_looks: 0,
        measured: Vec::new(),
        known: Vec::new(),
    };
    let mut watched: Vec<_> = offsets.map(new).collect();
    let channels: Vec<_> = watched.iter().map(|w| nfm(place(w.offset))).collect();
    let mut detector = detector(&channels, RATE);
    let mut levels = Levels::new(QuietLevels::default(), &channels, &detector);
    let mut recording = Recording::open();
    let mut output = vec![Complex::default(); LOOK];
    let mut looks = 0_u32;
    loop {
        let iq = recording.take(LOOK);
        if iq.len() < LOOK {
            break;
        }
        detector.push(&iq, |_, _| {}).expect("IQ");
        levels.observe(&detector);
        looks += 1;
        for (slot, (watched, channel)) in watched.iter_mut().zip(&channels).enumerate() {
            let count = watched.vfo.process(&iq, &mut output).expect("IQ");
            let block = output[..count].iter();
            let level = db(mean(block.map(|s| f64::from(s.amplitude()))));
            watched.measured.push(level);
            let quiet = detector.quiet_level_db(slot).is_some();
            watched.quiet_looks += u32::from(quiet);
            if looks.is_multiple_of(100) {
                let level = levels.table.get(&LevelKey::of(channel));
                let known = level.filter(|level| level.is_known());
                watched.known.extend(known.map(|l| f64::from(l.level_db())));
            }
        }
    }
    eprintln!("offset kHz | quiet looks | measured dB | known - measured: median, least, most");
    let errors = watched.iter().filter_map(|w| w.report(looks));
    let errors: Vec<_> = errors.collect();
    let worst = errors.iter().copied().fold(0.0, f64::max);
    let judged = errors.len();
    eprintln!("{judged} quiet channels in the even part, at most {worst:.2} dB off");
    assert!(judged >= 20 && worst < WORST_DB);
}

const QUIET_MS: usize = 1_000;
const CALL_MS: usize = 2_500;
/// More than any check takes, so settling has its time too.
const OPENED_MS: usize = 1_000;
/// In dB above the quiet level. The call of the recording brings the noise
/// around it along, so it can only be made weaker.
const LOUDEST: i32 = 20;
/// For the quiet level that a gate takes from a strong call.
const STRONG: i32 = 30;

/// `iq` moved by `hz`.
fn shifted(iq: &[Complex], hz: i32) -> Vec<Complex> {
    let turn = f64::from(hz) / f64::from(RATE);
    let shift = |(&sample, n): (&Complex, u32)| {
        sample * signal::carrier(TAU * (turn * f64::from(n)).fract())
    };
    iq.iter().zip(0..).map(shift).collect()
}

/// A call at the center, with a level of 0 dB behind the filter: a tone of
/// 1 kHz with a deviation.
fn tone(samples: usize, deviation_hz: f64) -> Vec<Complex> {
    const VOICE_HZ: f64 = 1_000.0;
    let sample = |n| {
        let t = TAU * f64::from(n) / f64::from(RATE);
        signal::carrier(-deviation_hz / VOICE_HZ * (VOICE_HZ * t).cos())
    };
    (0_u32..).take(samples).map(sample).collect()
}

/// The strongest signal of the recording, moved to the center.
fn strongest(iq: &[Complex]) -> Vec<Complex> {
    let start = &iq[..200 * MS];
    let level = |&offset: &i32| measured_db(&nfm(place(offset)), RATE, start);
    let offset = (-27..27).map(|n| n * RASTER + RASTER / 2);
    let offset = offset.max_by(|a, b| level(a).total_cmp(&level(b)));
    let call = shifted(iq, -offset.expect("a raster"));
    let level_db = measured_db(&nfm(CENTER), RATE, &call);
    let gain = amplitude(-level_db);
    call.iter().map(|&sample| sample * gain).collect()
}

fn amplitude(db: f64) -> f32 {
    let amplitude = 10_f64.powf(db / 20.0);
    format!("{amplitude}").parse().expect("a level")
}

/// What a scan makes of a call.
struct Heard {
    /// It opens within a second, and is then heard to its end.
    whole: bool,
    /// The quiet level of the gate at the opening.
    quiet_db: Option<f32>,
}

/// A channel with one second of its own noise, and then a call.
struct Scene<'a> {
    iq: &'a [Complex],
    call: Vec<Complex>,
    offset: i32,
    quiet_db: f64,
}

impl Scene<'_> {
    fn hear(&self, above_db: i32, start: AutoStart) -> Heard {
        let limits = ClusterLimits {
            capture_rate_hz: RATE,
            edge_guard_hz: 1_000,
            vfo_span_hz: RATE,
            min_center_hz: CENTER,
            max_center_hz: CENTER,
        };
        let config = ClusterConfig {
            squelch: ClusterSquelch::Auto(start),
            ..ClusterConfig::default()
        };
        let channels = vec![nfm(place(self.offset))];
        let rate = f64::from(RATE);
        let scan = ClusterRotation::new(channels, limits, CENTER, rate, config);
        let gain = amplitude(self.quiet_db + f64::from(above_db));
        let mut iq = self.iq.to_vec();
        for (sample, &call) in iq[QUIET_MS * MS..].iter_mut().zip(&self.call) {
            *sample += call * gain;
        }
        let (mut first, mut audible, mut quiet_db) = (None, 0_usize, None);
        let hear = |block: ClusterBlock<'_>| {
            if block.audible.is_some() {
                first.get_or_insert(usize::try_from(block.end_sample).expect("short") / MS);
                audible += 10;
            }
            let mut changes = block.changes.iter();
            let opened = changes.find(|c| c.to == PathState::Listening);
            quiet_db = quiet_db.or(opened.and_then(|c| c.gate).map(|gate| gate.noise_floor_db));
        };
        scan.expect("a plan").push(&iq, hear).expect("IQ");
        let whole = first.is_some_and(|first| {
            let opened = (QUIET_MS..=QUIET_MS + OPENED_MS).contains(&first);
            opened && audible + 50 >= QUIET_MS + CALL_MS - first
        });
        Heard { whole, quiet_db }
    }

    /// The weakest level in whole dB above the quiet level, and how far the
    /// quiet level of the gate is off in a strong call.
    fn weakest(&self, start: AutoStart) -> (Option<i32>, Option<f64>) {
        let strong = self.hear(STRONG, start).quiet_db;
        let error = strong.map(|db| f64::from(db) - self.quiet_db);
        if !self.hear(LOUDEST, start).whole {
            return (None, error);
        }
        let (mut missed, mut heard) = (0, LOUDEST);
        while heard - missed > 1 {
            let middle = i32::midpoint(missed, heard);
            if self.hear(middle, start).whole {
                heard = middle;
            } else {
                missed = middle;
            }
        }
        (Some(heard), error)
    }
}

/// With a steady call, one that is too wide for the filter, and the call that
/// is in the recording.
#[test]
#[ignore = "needs a recording of a receiver in SDR_CLUSTER_IQ, in a release build"]
fn a_weak_call_opens_the_gate_in_a_recording_and_keeps_it_open() {
    const SEGMENTS: usize = 2;
    const OFFSETS: [i32; 4] = [-687_500, -137_500, 437_500, 687_500];
    let mut recording = Recording::open();
    eprintln!("call | offset kHz | settled, remembered: weakest dB, error of the quiet level");
    for _ in 0..SEGMENTS {
        let iq = recording.take((QUIET_MS + CALL_MS) * MS);
        recording.take(10_000 * MS);
        let after = &iq[QUIET_MS * MS..];
        let calls = [
            ("steady", tone(after.len(), 1_500.0)),
            ("wide", tone(after.len(), 6_000.0)),
            ("recorded", strongest(after)),
        ];
        for (name, call) in &calls {
            for offset in OFFSETS {
                let quiet_db = measured_db(&nfm(place(offset)), RATE, &iq);
                let scene = Scene {
                    iq: &iq,
                    call: shifted(call, offset),
                    offset,
                    quiet_db,
                };
                let before = scene.weakest(AutoStart::Settle);
                let now = scene.weakest(AutoStart::Remember);
                eprintln!("{name} | {} | {before:.1?} {now:.1?}", offset / 1_000);
                let weakest = now.0.expect("a call of 20 dB");
                assert!(before.0.is_none_or(|before| weakest <= before));
                assert!(now.1.is_some_and(|error| error.abs() < WORST_DB));
            }
        }
    }
}
