//! The wideband decoder taps as the block loop runs them: when each one
//! runs, and when it publishes its channel statistics.
use super::*;
use crate::acars_airband_lock::ACARS_STATS_EMIT_INTERVAL_MS;
use crate::controller::orbcomm::ORBCOMM_INIT_ERROR_PREFIX;

pub(super) mod counted_lines;

/// A span centred here holds every Orbcomm downlink channel.
const ORBCOMM_BAND_CENTER_HZ: f64 = 137_500_000.0;
const ACARS_STATS_INTERVAL: Duration = Duration::from_millis(ACARS_STATS_EMIT_INTERVAL_MS);

/// The time of a statistics message sent one interval ago, which makes
/// the next block due however fast the test runs.
fn an_interval_ago(interval: Duration) -> std::time::Instant {
    std::time::Instant::now().checked_sub(interval).unwrap()
}

/// The time of a statistics message that is not due again however slowly
/// the test runs: the time since an instant still ahead reads as zero.
fn not_due_for(interval: Duration) -> std::time::Instant {
    std::time::Instant::now() + interval
}

/// Channel count of every ACARS statistics message in `events`.
fn acars_stats(events: &[DspToUi]) -> Vec<usize> {
    events
        .iter()
        .filter_map(|event| match event {
            DspToUi::AcarsChannelStats(channels) => Some(channels.len()),
            _ => None,
        })
        .collect()
}

/// Channel count of every Orbcomm statistics message in `events`.
fn orbcomm_stats(events: &[DspToUi]) -> Vec<usize> {
    events
        .iter()
        .filter_map(|event| match event {
            DspToUi::OrbcommChannelStats(channels) => Some(channels.len()),
            _ => None,
        })
        .collect()
}

/// A running receiver with the ACARS airband lock engaged.
fn acars_engaged() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = playing();
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    assert!(state.acars.pre_lock.is_some(), "{:?}", drain(&rx));
    drain(&rx);
    (state, tx, rx)
}

/// A running receiver centred on `center_hz` with Orbcomm decode switched on.
fn orbcomm_enabled_at(
    center_hz: f64,
) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = playing();
    state.center_freq = center_hz;
    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    assert!(state.orbcomm.enabled, "{:?}", drain(&rx));
    drain(&rx);
    (state, tx, rx)
}

/// Start drops the bank of a lock that was engaged while stopped, so the
/// tap has to run on the lock alone and build the bank itself.
#[test]
fn an_engaged_acars_lock_rebuilds_a_dropped_bank_on_the_next_block() {
    let (mut state, tx, _rx) = acars_engaged();
    state.acars.bank = None;

    read_block(&mut state, &tx);

    assert!(state.acars.bank.is_some());
    assert!(!state.acars.init_failed);
}

#[test]
fn acars_channel_statistics_are_published_when_an_interval_has_passed() {
    let (mut state, tx, rx) = acars_engaged();
    let last_sent = an_interval_ago(ACARS_STATS_INTERVAL);
    state.acars.stats_emitted_at = last_sent;

    read_block(&mut state, &tx);

    assert_eq!(
        acars_stats(&drain(&rx)),
        [state.acars.region.channels().len()]
    );
    assert!(
        state.acars.stats_emitted_at > last_sent,
        "the interval starts again"
    );
}

#[test]
fn acars_channel_statistics_wait_out_the_interval() {
    let (mut state, tx, rx) = acars_engaged();
    state.acars.stats_emitted_at = not_due_for(ACARS_STATS_INTERVAL);

    read_block(&mut state, &tx);

    assert!(state.acars.bank.is_some());
    assert_eq!(acars_stats(&drain(&rx)), [0_usize; 0]);
}

#[test]
fn the_acars_tap_is_idle_without_a_lock() {
    let (mut state, tx, rx) = playing();
    state.acars.stats_emitted_at = an_interval_ago(ACARS_STATS_INTERVAL);

    read_block(&mut state, &tx);

    assert!(state.acars.bank.is_none());
    assert!(!state.acars.init_failed, "the tap did not try to build one");
    assert_eq!(acars_stats(&drain(&rx)), [0_usize; 0]);
}

/// A lock over a span that holds none of the region's channels: the
/// receiver is still where a fresh controller starts, far from the airband.
#[test]
fn an_acars_bank_that_cannot_start_publishes_no_statistics() {
    let (mut state, tx, rx) = playing();
    state.acars.pre_lock = Some(test_pre_lock_snapshot());
    state.acars.stats_emitted_at = an_interval_ago(ACARS_STATS_INTERVAL);

    read_block(&mut state, &tx);

    assert!(state.acars.init_failed);
    assert!(state.acars.bank.is_none());
    assert_eq!(acars_stats(&drain(&rx)), [0_usize; 0]);
}

/// Nothing has been published yet, so the first block does not wait.
#[test]
fn the_first_orbcomm_block_publishes_statistics() {
    let (mut state, tx, rx) = orbcomm_enabled_at(ORBCOMM_BAND_CENTER_HZ);
    assert!(state.orbcomm.stats_emitted_at.is_none());

    read_block(&mut state, &tx);

    assert_eq!(
        orbcomm_stats(&drain(&rx)),
        [sdr_orbcomm::ORBCOMM_CHANNELS_HZ.len()]
    );
    assert!(
        state.orbcomm.stats_emitted_at.is_some(),
        "the interval starts"
    );
}

#[test]
fn orbcomm_statistics_wait_out_the_interval() {
    let (mut state, tx, rx) = orbcomm_enabled_at(ORBCOMM_BAND_CENTER_HZ);
    state.orbcomm.stats_emitted_at = Some(not_due_for(ORBCOMM_STATS_INTERVAL));

    read_block(&mut state, &tx);

    assert!(state.orbcomm.bank.is_some());
    assert_eq!(orbcomm_stats(&drain(&rx)), [0_usize; 0]);
}

#[test]
fn orbcomm_statistics_are_published_again_after_the_interval() {
    let (mut state, tx, rx) = orbcomm_enabled_at(ORBCOMM_BAND_CENTER_HZ);
    state.orbcomm.stats_emitted_at = Some(an_interval_ago(ORBCOMM_STATS_INTERVAL));

    read_block(&mut state, &tx);

    assert_eq!(
        orbcomm_stats(&drain(&rx)),
        [sdr_orbcomm::ORBCOMM_CHANNELS_HZ.len()]
    );
}

#[test]
fn the_orbcomm_tap_is_idle_while_switched_off() {
    let (mut state, tx, rx) = playing();
    state.center_freq = ORBCOMM_BAND_CENTER_HZ;

    read_block(&mut state, &tx);

    assert!(state.orbcomm.bank.is_none());
    assert_eq!(orbcomm_stats(&drain(&rx)), [0_usize; 0]);
}

/// Switched on with the receiver where a fresh controller starts, which
/// holds no Orbcomm channel: the decoder says so once, not once a block.
#[test]
fn an_orbcomm_bank_that_cannot_start_says_so_once_and_publishes_no_statistics() {
    let (mut state, tx, rx) = orbcomm_enabled_at(DEFAULT_CENTER_FREQ);

    read_block(&mut state, &tx);
    read_block(&mut state, &tx);

    let events = drain(&rx);
    let refusals = events
        .iter()
        .filter(
            |event| matches!(event, DspToUi::Error(m) if m.starts_with(ORBCOMM_INIT_ERROR_PREFIX)),
        )
        .count();
    assert_eq!(refusals, 1, "{events:?}");
    assert!(state.orbcomm.init_failed);
    assert_eq!(orbcomm_stats(&events), [0_usize; 0]);
}
