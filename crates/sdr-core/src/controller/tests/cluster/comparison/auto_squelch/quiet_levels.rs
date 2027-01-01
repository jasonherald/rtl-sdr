//! What the sequential scanner remembers of its channels (#1246).
use super::*;
use sdr_scanner::SquelchState;

mod resets;
mod scan_log;

const SCAN_RATE: f64 = 250_000.0;
const BLOCK: usize = 2_500; // 10 ms
/// Gives a channel a background of about -70 dBFS.
const QUIET_NOISE: f32 = 0.0018;
/// 12 dB above it. Settling takes that for the background.
const WEAK_CALL: f32 = 0.001_25;
/// Settle and dwell, in blocks.
const SHORTEST_VISIT: usize = 13;
/// 50 blocks to settle, and the dwell.
const SETTLING_VISIT: usize = 50 + SHORTEST_VISIT;
/// The queue of an RTL-SDR at this rate.
const QUEUED: usize = (sdr_source_rtlsdr::PAIRS_PER_TRANSFER as usize).div_ceil(BLOCK);
/// 3 s of static, and the hang.
const STATIC_VISIT: usize = 400;
/// So far apart that no two of them are in one window.
const SPACING: i32 = 1_000_000;
const TOLERANCE_DB: f32 = 2.0;

struct Scan {
    rig: Rig,
    cursor: Arc<AtomicUsize>,
    signal: mpsc::Sender<replay::Burst>,
    channels: Vec<i32>,
}

fn hz(offset: i32) -> u64 {
    bookmark(offset).key.frequency_hz
}

impl Scan {
    /// An Airspy starts a new stream with each tune. An RTL-SDR hands over a
    /// USB transfer from before, and adds `dc`.
    fn start_on(device: SourceType, block: usize, dc: f32, channels: &[i32]) -> Self {
        Self::start_at(SCAN_RATE, device, block, dc, channels)
    }

    fn start_at(rate: f64, device: SourceType, block: usize, dc: f32, channels: &[i32]) -> Self {
        let cursor = Arc::new(AtomicUsize::new(0));
        let (signal, bursts) = mpsc::channel();
        let queue = match device {
            SourceType::RtlSdr => sdr_source_rtlsdr::PAIRS_PER_TRANSFER as usize,
            _ => 0,
        };
        let mut rig = Rig::live(|source| {
            let clock = cursor.clone();
            let replay = replay::Replay::sweeping(rate, clock, source, bursts, QUIET_NOISE);
            Box::new(replay.with_queue(queue, dc))
        });
        configure(&mut rig, rate, device);
        rig.state.bufs.iq.resize(block, Complex::default());
        rig.command(UiToDsp::SetSquelchEnabled(false));
        rig.command(UiToDsp::SetAutoSquelch(true));
        Self {
            rig,
            cursor,
            signal,
            channels: channels.to_vec(),
        }
    }

    fn start(device: SourceType, block: usize) -> Self {
        Self::start_on(device, block, 0.0, &[OFFSET, -OFFSET])
    }

    /// An Airspy and `count` channels that are far apart.
    fn start_wide(count: i32) -> Self {
        let channels: Vec<_> = (0..count).map(|n| n * SPACING).collect();
        Self::start_on(SourceType::Airspy, BLOCK, 0.0, &channels)
    }

    fn scan(&mut self) {
        let channels = self.channels.iter().map(|&offset| bookmark(offset));
        start_scan(&mut self.rig, Mode::Sequential, channels.collect());
    }

    /// A scan that knows its channels, and is back on the first one.
    fn warm(mut self) -> Self {
        self.scan();
        self.rotate(500);
        assert!(self.channels.iter().all(|&at| self.level_db(at).is_some()));
        self
    }

    fn center(&self) -> u64 {
        self.rig.state.center_freq as u64
    }

    fn level_db(&self, offset: i32) -> Option<f32> {
        let levels = &self.rig.state.scan.levels;
        levels.nfm_level_db(hz(offset), BANDWIDTH)
    }

    fn known(&self) -> usize {
        self.rig.state.scan.levels.known_channels()
    }

    fn state(&self) -> ScannerState {
        self.rig.state.scan.scanner.state()
    }

    /// Read until `done`, which has to be so after `limit` blocks. Returns how
    /// many it took.
    #[track_caller]
    fn read_until(&mut self, limit: usize, done: impl Fn(&Self) -> bool) -> usize {
        for blocks in 0..limit {
            if done(self) {
                return blocks;
            }
            read_block(&mut self.rig);
        }
        assert!(done(self), "not after {limit} blocks");
        limit
    }

    /// Read until the scanner hops. Returns the number of blocks.
    #[track_caller]
    fn leave_channel(&mut self, limit: usize) -> usize {
        let center = self.center();
        self.read_until(limit, |scan| scan.center() != center)
    }

    /// Visit each channel once. Returns the blocks of each visit.
    #[track_caller]
    fn rotate(&mut self, limit: usize) -> Vec<usize> {
        let visits = 0..self.channels.len();
        visits.map(|_| self.leave_channel(limit)).collect()
    }

    #[track_caller]
    fn go_to(&mut self, offset: i32) {
        for _ in 0..self.channels.len() {
            if self.center() != hz(offset) {
                self.leave_channel(SHORTEST_VISIT);
            }
        }
        assert_eq!(self.center(), hz(offset));
    }

    fn transmit(&self, offset: i32, modulation: replay::Modulation, seconds: usize) {
        let start = self.cursor.load(Ordering::Relaxed);
        self.signal
            .send(replay::Burst {
                modulation,
                hz: hz(offset),
                tone_hz: None,
                start,
                end: start + samples(self.rig.state.sample_rate, seconds * 1000),
            })
            .expect("connected replay");
    }

    /// Whether a call on the first channel that starts now is heard within a
    /// second.
    fn hears(&mut self, modulation: replay::Modulation) -> bool {
        self.transmit(self.channels[0], modulation, 60);
        let blocks = samples(self.rig.state.sample_rate, 1000) / self.rig.state.bufs.iq.len();
        (0..blocks).any(|_| {
            read_block(&mut self.rig);
            self.state() == ScannerState::Listening
        })
    }

    /// The level of everything moves and no command tells, as with an
    /// amplifier in the antenna cable.
    fn drift(&mut self, tenths_db: i32) {
        let source = self.rig.state.source.as_mut().unwrap();
        source.set_gain_profile(false, tenths_db).unwrap();
    }

    fn lock_out(&mut self, offset: i32) {
        self.rig
            .command(UiToDsp::LockoutScannerChannel(bookmark(offset).key));
    }
}

#[test]
fn a_hop_applies_the_remembered_level_without_settling() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK).warm();
    for _ in 0..6 {
        let center = scan.center();
        let mut blocks = 0;
        while scan.center() == center {
            let gate = scan.rig.state.radio.if_chain();
            assert!(gate.squelch_ready());
            read_block(&mut scan.rig);
            blocks += 1;
            assert!(blocks <= SHORTEST_VISIT, "no hop");
            assert!(!scan.rig.state.radio.if_chain().squelch_open());
            assert_eq!(scan.rig.state.scan.squelch, SquelchState::Closed);
            assert_silence(&scan.rig.state);
        }
        assert_eq!(blocks, SHORTEST_VISIT);
    }
}

#[test]
fn a_weak_call_in_progress_on_landing_is_heard_at_any_block_rate() {
    for block in [1_000, BLOCK, 16_384] {
        for device in [SourceType::Airspy, SourceType::RtlSdr] {
            let mut scan = Scan::start(device, block).warm();
            assert!(
                scan.hears(replay::Modulation::Weak(WEAK_CALL)),
                "{device:?}, {block} samples"
            );
            assert_eq!(scan.center(), hz(OFFSET));
            // Five seconds of it do not change the level.
            let before = scan.level_db(OFFSET);
            for _ in 0..samples(SCAN_RATE, 5_000) / block {
                read_block(&mut scan.rig);
                assert!(scan.rig.state.radio.if_chain().squelch_open());
            }
            scan.lock_out(OFFSET);
            assert_eq!(scan.level_db(OFFSET), before);
        }
    }
    // Settling mutes the same call.
    let mut scan = Scan::start(SourceType::Airspy, BLOCK);
    scan.scan();
    assert!(!scan.hears(replay::Modulation::Weak(WEAK_CALL)));
}

/// The first channel was loud until the tune. Its last half a second comes
/// after the tune, and is not a call on the second one.
#[test]
fn stale_samples_after_a_hop_neither_open_nor_teach_the_next_channel() {
    // At the last rate the scanner does not wait for a transfer to pass.
    for (rate, dc) in [(SCAN_RATE, 0.0), (SCAN_RATE, 0.01), (3_200_000.0, 0.0)] {
        let (device, block) = (SourceType::RtlSdr, samples(rate, 10));
        let mut scan = Scan::start_at(rate, device, block, dc, &[OFFSET, -OFFSET]).warm();
        let level = scan.level_db(-OFFSET).unwrap();
        assert!(scan.hears(replay::Modulation::Steady(VOICE_HZ)));
        scan.lock_out(OFFSET);
        assert_eq!(scan.center(), hz(-OFFSET));
        for _ in 0..QUEUED + 2 * SHORTEST_VISIT {
            read_block(&mut scan.rig);
            assert_ne!(scan.state(), ScannerState::Listening, "{rate}, {dc}");
            assert_silence(&scan.rig.state);
        }
        scan.rig.command(UiToDsp::SetScannerEnabled(false));
        let after = scan.level_db(-OFFSET).unwrap();
        assert!((after - level).abs() < TOLERANCE_DB, "{level} to {after}");
    }
}

/// Of a visit, 34 ms would be left after the samples from before, which is
/// less than one reading.
#[test]
fn a_level_falls_within_three_visits_also_where_the_queue_fills_most_of_one() {
    const VISIT: usize = 24; // the queue, the settle time and the dwell
    let device = SourceType::RtlSdr;
    let mut scan = Scan::start_at(1_920_000.0, device, 16_384, 0.0, &[OFFSET, -OFFSET]);
    scan.drift(200);
    let mut scan = scan.warm();
    let high = scan.level_db(OFFSET).unwrap();
    scan.drift(0);
    for _ in 0..3 {
        scan.rotate(VISIT);
    }
    let after = scan.level_db(OFFSET).unwrap();
    assert!(
        (high - after - 20.0).abs() < TOLERANCE_DB,
        "{high} to {after}"
    );
}

/// As it is used: an Airspy at its lower rate, with reads of full size.
#[test]
fn the_second_rotation_on_an_airspy_does_not_settle_and_hears_a_weak_call() {
    const VISIT: usize = 20; // 130 ms
    const WEAKER_CALL: f32 = WEAK_CALL / 3.0; // as the noise, in a wider window
    let channels = [0, 25_000, 400_000, SPACING, 3 * SPACING];
    let mut scan = Scan::start_at(AIRSPY_RATE, SourceType::Airspy, 16_384, 0.0, &channels).warm();
    for _ in channels {
        assert!(scan.rig.state.radio.if_chain().squelch_ready());
        assert_eq!(scan.leave_channel(VISIT), VISIT);
    }
    scan.leave_channel(VISIT);
    scan.transmit(0, replay::Modulation::Weak(WEAKER_CALL), 60);
    scan.read_until(channels.len() * VISIT, |scan| {
        scan.state() == ScannerState::Listening
    });
    assert_eq!(scan.center(), hz(0));
}

/// It is 30 dB over the background, and the DC blocker learns it anew after
/// each tune.
#[test]
fn the_offset_of_a_receiver_opens_no_gate_after_a_hop() {
    let mut scan = Scan::start_on(SourceType::RtlSdr, BLOCK, 0.01, &[OFFSET, -OFFSET]).warm();
    for _ in 0..6 {
        let center = scan.center();
        let blocks = scan.read_until(QUEUED + SHORTEST_VISIT, |scan| {
            assert_ne!(scan.state(), ScannerState::Listening);
            scan.center() != center
        });
        assert!(blocks >= QUEUED, "left on samples from before");
    }
}

#[test]
fn a_rejected_hop_teaches_nothing() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK);
    // Long enough to check a level.
    let channels = [OFFSET, -OFFSET].map(|offset| ScannerChannel {
        dwell_ms: 500,
        ..bookmark(offset)
    });
    start_scan(&mut scan.rig, Mode::Sequential, channels.into());
    for _ in 0..3 {
        // The receiver stays on the first channel.
        scan.rig
            .reject
            .send(SourceError::TuneFailed("PLL unlocked".into()))
            .unwrap();
        scan.read_until(200, |scan| scan.rig.state.scan.retune_failed);
        let before = scan.level_db(OFFSET);
        assert!(before.is_some());
        scan.drift(-200);
        scan.read_until(100, |scan| !scan.rig.state.scan.retune_failed);
        scan.drift(0);
        assert_eq!(scan.level_db(OFFSET), before);
        assert_eq!(scan.known(), 1);
    }
    scan.leave_channel(200);
    scan.leave_channel(200);
    assert_eq!(scan.known(), 2);
}

#[test]
fn the_last_visit_of_a_scan_counts_too() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK);
    scan.scan();
    for _ in 0..SETTLING_VISIT - 5 {
        read_block(&mut scan.rig);
    }
    assert!(scan.level_db(OFFSET).is_none());
    scan.rig.command(UiToDsp::SetScannerEnabled(false));
    assert!(scan.level_db(OFFSET).is_some());
}

#[test]
fn a_visit_that_the_user_moves_off_the_channel_teaches_nothing() {
    for offset in [0.0, 5_000.0] {
        let mut scan = Scan::start(SourceType::Airspy, BLOCK);
        scan.scan();
        for _ in 0..20 {
            read_block(&mut scan.rig);
        }
        scan.rig.command(UiToDsp::SetVfoOffset(offset));
        scan.rig.command(UiToDsp::SetVfoOffset(0.0));
        scan.leave_channel(200);
        let known = scan.known();
        assert_eq!(known, usize::from(offset == 0.0));
    }
}

#[test]
fn a_level_settled_in_a_call_falls_within_three_quiet_visits() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK);
    scan.scan();
    scan.transmit(OFFSET, replay::Modulation::Weak(WEAK_CALL), 1);
    scan.rotate(SETTLING_VISIT);
    let (wrong, right) = (
        scan.level_db(OFFSET).unwrap(),
        scan.level_db(-OFFSET).unwrap(),
    );
    assert!(wrong > right + 2.0 * TOLERANCE_DB, "{wrong} and {right}");
    scan.read_until(60, |scan| {
        scan.cursor.load(Ordering::Relaxed) > SCAN_RATE as usize
    });
    scan.go_to(OFFSET);
    for _ in 0..3 {
        scan.rotate(SHORTEST_VISIT);
    }
    let healed = scan.level_db(OFFSET).unwrap();
    assert!((healed - right).abs() < TOLERANCE_DB, "{healed}");
    assert!(scan.hears(replay::Modulation::Weak(WEAK_CALL)));
}

#[test]
fn a_weak_call_is_heard_again_soon_after_a_carrier_that_was_taken_for_stuck() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK).warm();
    scan.transmit(OFFSET, replay::Modulation::Steady(VOICE_HZ), 125);
    let held = scan.leave_channel(12_500);
    assert!(held > 12_000, "{held}");
    assert!(scan.level_db(OFFSET).unwrap() > -20.0);
    // The other channel keeps its level: the background is as it was.
    scan.rotate(SHORTEST_VISIT);
    // To the end of the carrier, which no visit takes for a call again.
    for _ in 0..500 {
        read_block(&mut scan.rig);
        assert_ne!(scan.state(), ScannerState::Listening);
    }
    assert!(scan.cursor.load(Ordering::Relaxed) > samples(SCAN_RATE, 125_000));
    scan.go_to(OFFSET);
    for _ in 0..3 {
        scan.rotate(SHORTEST_VISIT);
    }
    assert!(scan.hears(replay::Modulation::Weak(WEAK_CALL)));
}

/// Louder than the margin, but there all the time: settling learns it, while
/// a start from the level of other channels would hold the scan for minutes.
#[test]
fn a_steady_signal_on_a_new_channel_does_not_hold_the_scan() {
    let mut scan = Scan::start_wide(5);
    scan.transmit(4 * SPACING, replay::Modulation::Weak(WEAK_CALL), 60);
    scan.scan();
    for _ in 0..5 {
        scan.rotate(SETTLING_VISIT);
    }
}

/// The hiss of the first channel tells of the others, so that they settle
/// again, in silence. When it is gone, weak calls are heard again.
#[test]
fn a_background_that_rises_everywhere_is_heard_on_one_channel_only() {
    let mut scan = Scan::start_wide(10).warm();
    scan.drift(200);
    scan.leave_channel(STATIC_VISIT);
    assert_eq!(scan.known(), 1);
    for _ in 1..10 {
        let center = scan.center();
        scan.read_until(SETTLING_VISIT, |scan| {
            assert_silence(&scan.rig.state);
            scan.center() != center
        });
    }
    assert_eq!(scan.known(), 10);
    scan.rotate(SHORTEST_VISIT);
    scan.drift(0);
    for _ in 0..3 {
        scan.rotate(SHORTEST_VISIT);
    }
    assert!(scan.hears(replay::Modulation::Weak(WEAK_CALL)));
}

/// It comes and goes, so that its level falls and is too low again.
#[test]
fn one_channel_that_hisses_now_and_then_makes_the_others_settle_once() {
    let mut scan = Scan::start_wide(10).warm();
    for burst in 0..3 {
        scan.go_to(0);
        scan.transmit(0, replay::Modulation::Hiss(10.0 * QUIET_NOISE), 20);
        scan.leave_channel(STATIC_VISIT);
        assert_eq!(scan.known(), if burst == 0 { 1 } else { 10 });
        // To the end of the hiss, and until the level has fallen.
        for _ in 0..20 {
            scan.rotate(SETTLING_VISIT);
        }
        assert_eq!(scan.known(), 10);
        assert!(scan.level_db(0).unwrap() < -65.0);
    }
}

/// Listening by hand has the slow rules for a fall too.
#[test]
fn the_rules_for_a_visit_end_with_the_scan() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK).warm();
    scan.rig.command(UiToDsp::SetScannerEnabled(false));
    scan.drift(-200);
    for _ in 0..40 {
        read_block(&mut scan.rig);
    }
    let gate = scan.rig.state.radio.if_chain().squelch_diagnostic();
    assert!(gate.noise_floor_db > -80.0, "{}", gate.noise_floor_db);
}

#[test]
fn a_gap_in_the_samples_does_not_set_a_level() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK).warm();
    let level = scan.level_db(OFFSET).unwrap();
    scan.drift(-20_000);
    for _ in 0..8 {
        scan.rotate(SHORTEST_VISIT);
    }
    scan.drift(0);
    for _ in 0..4 {
        scan.rotate(SHORTEST_VISIT);
    }
    let after = scan.level_db(OFFSET).unwrap();
    assert!((after - level).abs() < TOLERANCE_DB, "{after}");
}
