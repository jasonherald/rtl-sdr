//! Auto-squelch in a cluster scan: the path of a channel is made once a call
//! is there, and still has to know how loud the channel is without it.

mod common;
#[path = "common/noise.rs"]
mod noise;
#[path = "common/signal.rs"]
mod signal;

use common::{CENTER, channel};
use sdr_dsp::noise::PowerSquelchDiagnostic;
use sdr_scanner::ScannerChannel;
use sdr_scanner::cluster::{
    AutoStart, ClusterBlock, ClusterConfig, ClusterLimits, ClusterRotation, ClusterSquelch,
    PathState,
};
use sdr_types::Complex;
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_4, TAU};

const RATE: u32 = 125_000;
const MS: usize = RATE as usize / 1_000;
/// Of the detector, and so the length of a block of audio.
const LOOK_MS: usize = 10;
const BANDWIDTH_HZ: f64 = 12_500.0;
const PEAK: f32 = 0.02;
const OFFSET: i32 = 20_000;
const NEIGHBOR: i32 = OFFSET + 12_500;
const REMEMBER: ClusterSquelch = ClusterSquelch::Auto(AutoStart::Remember);
const SETTLE: ClusterSquelch = ClusterSquelch::Auto(AutoStart::Settle);
/// Longer than a visit of a quiet window.
const QUIET_MS: usize = 1_000;
/// The level of the gate must be this close to the true one.
const CLOSE_DB: f32 = 1.5;
/// What the start of a call loses until its channel is confirmed. The same
/// as with a manual squelch at the right level.
const START_MS: usize = 150;
/// And what its end has more, until the gate closes.
const END_MS: usize = 30;

fn amplitude(db: f64) -> f32 {
    let amplitude = 10_f64.powf(db / 20.0);
    format!("{amplitude}").parse().expect("a level")
}

/// What the squelch measures on a quiet channel, for noise of `peak`.
fn quiet_db(peak: f32) -> f64 {
    let power = 2.0 / 3.0 * f64::from(peak).powi(2) * BANDWIDTH_HZ / f64::from(RATE);
    10.0 * (power * FRAC_PI_4).log10()
}

/// One second of a carrier of amplitude 1 with a voice of 1 kHz. It goes on
/// from its end to its start, so it is made only once.
fn call(offset: i32) -> Vec<Complex> {
    let sample = |n| {
        let t = TAU * f64::from(n) / f64::from(RATE);
        signal::carrier(f64::from(offset) * t - 1.5 * (1_000.0 * t).cos())
    };
    (0..RATE).map(sample).collect()
}

/// One second of noise that fills the channel at [`OFFSET`], with about the
/// power of a call.
fn hiss() -> Vec<Complex> {
    const HOLD: u32 = 16;
    let mut noise = noise::Noise::new(1.2);
    let mut held = Complex::default();
    let sample = |n| {
        if n % HOLD == 0 {
            held = noise.sample();
        }
        held * signal::carrier(f64::from(OFFSET) * TAU * f64::from(n) / f64::from(RATE))
    };
    (0..RATE).map(sample).collect()
}

/// A signal that is made while it is heard, and the scan that hears it.
struct Air {
    scan: ClusterRotation,
    noise: noise::Noise,
    /// Added to the noise, in dB.
    louder_db: f64,
    /// The window that has the calls, if only one has.
    only_window: Option<usize>,
    calls: HashMap<i32, Vec<Complex>>,
    /// The place in the second of a call.
    place: usize,
    /// The audible time, in samples, since it was last asked for.
    audible: usize,
    /// The gate at each confirmed call, and if its level was from before.
    openings: Vec<(PowerSquelchDiagnostic, bool)>,
}

impl Air {
    fn new(channels: Vec<ScannerChannel>, squelch: ClusterSquelch) -> Self {
        let limits = ClusterLimits {
            capture_rate_hz: RATE,
            edge_guard_hz: 2_000,
            vfo_span_hz: RATE,
            min_center_hz: CENTER,
            max_center_hz: CENTER + 10_000_000,
        };
        let config = ClusterConfig {
            squelch,
            ..ClusterConfig::default()
        };
        let scan = ClusterRotation::new(channels, limits, CENTER, f64::from(RATE), config);
        Self {
            scan: scan.expect("a plan"),
            noise: noise::Noise::new(PEAK),
            louder_db: 0.0,
            only_window: None,
            calls: HashMap::new(),
            place: 0,
            audible: 0,
            openings: Vec::new(),
        }
    }

    fn one(squelch: ClusterSquelch) -> Self {
        Self::new(vec![channel("one", OFFSET)], squelch)
    }

    /// `ms` of noise with calls at offsets, so many dB above the quiet level.
    /// Returns for how many ms something was audible.
    fn play(&mut self, ms: usize, calls: &[(i32, f64)]) -> usize {
        const READ_MS: usize = 10;
        let gain = amplitude(self.louder_db);
        for &(offset, _) in calls {
            self.calls.entry(offset).or_insert_with(|| call(offset));
        }
        self.audible = 0;
        for _ in 0..ms / READ_MS {
            let mut read: Vec<_> = (0..READ_MS * MS)
                .map(|_| self.noise.sample() * gain)
                .collect();
            let window = self.scan.visit().0;
            let there = self.only_window.is_none_or(|only| only == window);
            for &(offset, above_db) in calls.iter().filter(|_| there) {
                let amplitude = amplitude(quiet_db(PEAK) + above_db);
                let call = self.calls[&offset].iter().cycle().skip(self.place);
                for (sample, &call) in read.iter_mut().zip(call) {
                    *sample += call * amplitude;
                }
            }
            self.place = (self.place + read.len()) % (1_000 * MS);
            self.hear(&read);
        }
        self.audible / MS
    }

    fn hear(&mut self, read: &[Complex]) {
        let (audible, openings) = (&mut self.audible, &mut self.openings);
        // A window can end within a read. The rest of it is then lost, as the
        // receiver is tuned.
        let hear = |block: ClusterBlock<'_>| {
            *audible += usize::from(block.audible.is_some()) * LOOK_MS * MS;
            let changes = block.changes.iter();
            let opened = changes.filter(|change| change.to == PathState::Listening);
            openings.extend(opened.filter_map(|c| c.gate.map(|gate| (gate, c.remembered))));
        };
        self.scan.push(read, hear).expect("IQ");
    }

    /// The level of the last opening, above the true one.
    fn error_db(&self) -> f32 {
        let (gate, remembered) = self.openings.last().expect("a call");
        assert!(remembered, "settled on the call");
        let quiet: f32 = format!("{}", quiet_db(PEAK)).parse().expect("a level");
        gate.noise_floor_db - quiet
    }
}

fn heard_whole(heard_ms: usize, call_ms: usize) -> bool {
    (call_ms - START_MS..=call_ms + END_MS).contains(&heard_ms)
}

#[test]
fn a_weak_call_is_heard_from_its_start_to_its_end() {
    for above_db in [12.0, 15.0, 30.0] {
        let mut air = Air::one(REMEMBER);
        assert_eq!(air.play(QUIET_MS, &[]), 0);
        let heard = air.play(3_000, &[(OFFSET, above_db)]);
        assert!(heard_whole(heard, 3_000), "{above_db} dB: {heard} ms");
        assert!(air.error_db().abs() < CLOSE_DB, "{}", air.error_db());
        assert!(air.play(1_000, &[]) <= END_MS);
    }
    // Clear enough for the fast check of a new call.
    let mut air = Air::one(REMEMBER);
    air.play(QUIET_MS, &[]);
    assert!(air.play(500, &[(OFFSET, 30.0)]) >= 470);
}

#[test]
fn a_strong_call_leaves_no_raised_level_for_the_next_weak_one() {
    let mut air = Air::one(REMEMBER);
    air.play(QUIET_MS, &[]);
    for _ in 0..3 {
        assert!(heard_whole(air.play(5_000, &[(OFFSET, 50.0)]), 5_000));
        // Just longer than the hang.
        air.play(2_500, &[]);
        let heard = air.play(2_000, &[(OFFSET, 12.0)]);
        assert!(heard_whole(heard, 2_000), "{heard} ms");
        assert!(air.error_db().abs() < CLOSE_DB, "{}", air.error_db());
        air.play(2_500, &[]);
    }
}

/// On the next channel but not in the list, and then on the list as well. Its
/// deviation is small, so that it stays within its own channel. What a wide
/// one puts into this channel is not tested here.
#[test]
fn a_strong_narrow_call_of_a_neighbor_does_not_raise_the_level() {
    const STRONG: (i32, f64) = (NEIGHBOR, 45.0);
    for listed in [false, true] {
        let mut channels = vec![channel("one", OFFSET)];
        channels.extend(listed.then(|| channel("neighbor", NEIGHBOR)));
        let mut air = Air::new(channels, REMEMBER);
        air.play(QUIET_MS, &[]);
        air.play(5_000, &[STRONG]);
        air.play(2_500, &[]);
        let heard = air.play(2_000, &[(OFFSET, 12.0)]);
        assert!(heard_whole(heard, 2_000), "{listed}: {heard} ms");
        assert!(air.error_db().abs() < CLOSE_DB, "{}", air.error_db());
    }
}

#[test]
fn a_window_full_of_calls_does_not_raise_a_level() {
    let offsets = [-45_000, -32_500, -20_000, -7_500, 7_500, OFFSET, NEIGHBOR];
    let mut air = Air::new(offsets.map(|hz| channel("any", hz)).to_vec(), REMEMBER);
    air.play(QUIET_MS, &[]);
    let others = offsets.iter().filter(|&&hz| hz != OFFSET);
    let calls: Vec<_> = others.map(|&hz| (hz, 35.0)).collect();
    air.play(10_000, &calls);
    air.play(2_500, &[]);
    assert!(heard_whole(air.play(2_000, &[(OFFSET, 12.0)]), 2_000));
    assert!(air.error_db().abs() < CLOSE_DB, "{}", air.error_db());
}

/// Each visit is only long enough for a part of what it takes.
#[test]
fn the_levels_are_carried_from_visit_to_visit() {
    let far = channel("far", 1_000_000);
    let mut air = Air::new(vec![channel("one", OFFSET), far], REMEMBER);
    assert_eq!(air.scan.visit().1, 2);
    air.play(QUIET_MS, &[]);
    // The simulated receiver is not tuned: a call is in both windows.
    for _ in 0..3 {
        let heard = air.play(2_000, &[(OFFSET, 12.0)]);
        assert!(heard > 1_500, "{heard} ms");
        assert!(air.error_db().abs() < CLOSE_DB, "{}", air.error_db());
        air.play(2_500, &[]);
    }
}

/// The background goes up and down by 3 dB, with a call now and then. One
/// that comes and goes between two looks would be a chance to open on noise.
#[test]
fn no_static_is_heard_while_the_background_changes() {
    const STEPS: u32 = 12;
    let mut air = Air::one(REMEMBER);
    for step in 0..STEPS {
        air.louder_db = 3.0 * (f64::from(step) * TAU / f64::from(STEPS)).sin();
        assert_eq!(air.play(5_000, &[]), 0, "{step}");
        for (call_ms, above_db) in [(10, 30.0), (30, 25.0), (1_000, 20.0)] {
            let heard = air.play(call_ms, &[(OFFSET, above_db)]);
            let after = air.play(2_500, &[]);
            assert!(heard + after <= call_ms + 30, "{step}: {after} ms");
        }
    }
}

/// As with another antenna, and then an amplifier. The gate finds out on the
/// first call, and the other channels do not repeat it.
#[test]
fn a_background_that_got_much_louder_is_heard_once_each_time() {
    let channels = [-45_000, -20_000, OFFSET];
    let mut air = Air::new(channels.map(|hz| channel("any", hz)).to_vec(), REMEMBER);
    air.play(2_500, &[]);
    for louder_db in [12.0, 24.0] {
        air.louder_db = louder_db;
        let strong = louder_db + 18.0;
        let heard = channels.map(|hz| air.play(500, &[(hz, strong)]) + air.play(6_000, &[]));
        assert!((500..4_500).contains(&heard[0]), "{louder_db}: {heard:?}");
        let others = heard[1..].iter();
        assert!(
            others.clone().all(|ms| (400..600).contains(ms)),
            "{louder_db}: {heard:?}"
        );
    }
}

/// A signal that is there from the first look on, and never a quiet look. A
/// short one of static stands for a carrier of two minutes: the gate corrects
/// a level that settled too low after both, and `sdr-dsp` tests when.
#[test]
fn a_signal_that_never_ends_holds_the_scan_only_once() {
    let channels = vec![channel("one", OFFSET), channel("far", 1_000_000)];
    let mut air = Air::new(channels, REMEMBER);
    air.only_window = Some(air.scan.visit().0);
    let held = air.play(1_500, &[(OFFSET, 20.0)]);
    assert!(held > 500, "{held} ms");
    air.calls.insert(OFFSET, hiss());
    let held = air.play(8_000, &[(OFFSET, 20.0)]);
    assert!((2_000..4_500).contains(&held), "{held} ms");
    air.calls.clear();
    assert_eq!(air.play(5_000, &[(OFFSET, 20.0)]), 0);
    // Once it is gone, a call is heard again.
    air.play(1_500, &[]);
    let heard = air.play(2_000, &[(OFFSET, 12.0)]);
    assert!(heard > 1_500, "{heard} ms");
    assert!(air.error_db().abs() < CLOSE_DB, "{}", air.error_db());
}

/// Nothing is known at the first look, so it settles as it does without
/// levels. The static after the call stays muted.
#[test]
fn a_call_from_the_first_look_on_settles() {
    for squelch in [REMEMBER, SETTLE] {
        let mut air = Air::one(squelch);
        let heard = air.play(3_000, &[(OFFSET, 40.0)]);
        assert!((2_000..2_500).contains(&heard), "{heard} ms");
        assert!(air.openings.iter().all(|(_, remembered)| !remembered));
        assert!(air.play(2_500, &[]) <= 30);
    }
    // What it settled on is not kept.
    let mut air = Air::one(REMEMBER);
    air.play(3_000, &[(OFFSET, 40.0)]);
    air.play(2_500, &[]);
    assert!(heard_whole(air.play(2_000, &[(OFFSET, 12.0)]), 2_000));
}

/// As before: the scan does not stop for it.
#[test]
fn a_carrier_that_was_there_from_the_start_is_not_taken_for_a_call() {
    let mut air = Air::one(REMEMBER);
    let heard = air.play(10_000, &[(OFFSET, 14.0)]);
    let before = Air::one(SETTLE).play(10_000, &[(OFFSET, 14.0)]);
    assert_eq!(heard, before);
}
