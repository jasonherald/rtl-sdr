//! Exercise the normal open and live restart paths without receiver hardware.
use super::recording_acars::{MiniLikeSource, temp_wav};
use super::*;

const MINI_LOW: f64 = 3_000_000.0;
const MINI_HIGH: f64 = 6_000_000.0;
const R2_LOW: f64 = 2_500_000.0;
const R2_HIGH: f64 = 10_000_000.0;
/// The rate of the receivers here that are not an Airspy.
const OTHER_RATE: f64 = 2_400_000.0;
/// A saved Airspy rate that an R2 has and a Mini has not.
const SAVED_R2_LOW: u32 = 2_500_000;
/// The frontend decimation that Play chooses for NFM at 2.5 Msps.
const NFM_DECIMATION_AT_R2_LOW: f64 = 32.0;
/// The one that it chooses for WFM, at 2.4 Msps and at 3 Msps.
const WFM_DECIMATION: f64 = 8.0;
/// A saved Airspy rate that an R2 has and a Mini has not.
const SAVED_R2_HIGH: u32 = 10_000_000;
/// The frontend decimation that WFM gets at the R2's 10 Msps, and at the
/// Mini's 6 Msps.
const WFM_DECIMATION_AT_R2_HIGH: u32 = 32;
const WFM_DECIMATION_AT_MINI_HIGH: u32 = 16;
/// The frontend decimation under a decoder lock.
const LOCKED_DECIMATION: u32 = 1;
/// A decimation set by hand, which no test here gets from Play.
const BY_HAND: u32 = 4;

fn setup() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (tx, rx) = mpsc::channel();
    let mut state = DspState::new(tx.clone()).unwrap();
    state.source_factory = Some(|source| match source {
        SourceType::Airspy => Box::new(MiniLikeSource {
            rate: MINI_LOW,
            rates: &[MINI_LOW, MINI_HIGH],
        }),
        SourceType::RtlTcp => Box::new(MiniLikeSource {
            rate: 2_400_000.0,
            rates: &[1_024_000.0, 2_400_000.0],
        }),
        _ => Box::new(recording_acars::RecordingSource::default()),
    });
    state.sink.slot = AudioSinkSlot::network("127.0.0.1", 0, sdr_types::Protocol::TcpClient);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::RestoreSampleRates {
            rtl_hz: 2_400_000.0,
            airspy_hz: 10_000_000,
        },
    );
    (state, tx, rx)
}

#[test]
fn airspy_rapid_live_switches_report_the_same_capabilities_as_start() {
    let (mut state, tx, rx) = setup();
    for command in [
        select_source(1, SourceType::Network),
        UiToDsp::Start,
        select_source(2, SourceType::Airspy),
        select_source(3, SourceType::Network),
        select_source(4, SourceType::Airspy),
        UiToDsp::Stop,
        UiToDsp::Start,
    ] {
        handle_command(&mut state, &tx, command);
    }
    assert_capabilities(&rx);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

fn assert_capabilities(rx: &mpsc::Receiver<DspToUi>) {
    let mut lists = vec![];
    let mut devices = vec![];
    let mut errors = vec![];
    for message in drain(rx) {
        match message {
            DspToUi::SampleRateList {
                source_id,
                rates,
                current_hz,
            } => lists.push((source_id.0, rates, current_hz)),
            DspToUi::DeviceInfo(name) => devices.push(name),
            DspToUi::Error(message) => errors.push(message),
            _ => {}
        }
    }
    assert!(errors.is_empty(), "{errors:?}");
    let mini = vec![MINI_LOW, MINI_HIGH];
    let other = vec![2_400_000.0];
    assert_eq!(
        devices,
        [
            "recording",
            "mini-like",
            "recording",
            "mini-like",
            "mini-like"
        ]
    );
    assert_eq!(
        lists,
        [
            (1, other.clone(), 2_400_000.0),
            (2, mini.clone(), MINI_HIGH),
            (3, other, 2_400_000.0),
            (4, mini.clone(), MINI_HIGH),
            (4, mini, MINI_HIGH),
        ]
    );
}

#[test]
fn airspy_clamped_edit_survives_recording_refusal_reopen_and_switch() {
    let (mut state, tx, rx) = setup();
    handle_command(&mut state, &tx, select_source(1, SourceType::Airspy));
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert_eq!(state.sample_rate, MINI_HIGH);
    handle_command(&mut state, &tx, rate_request(4, 2_500_000.0));
    let wav = temp_wav("airspy-rate-lock");
    state.recording.iq_writer = Some(WavWriter::new(&wav.path(), 3_000_000, IQ_CHANNELS).unwrap());
    handle_command(&mut state, &tx, rate_request(5, MINI_HIGH));
    let replies = rx
        .try_iter()
        .filter_map(|m| match m {
            DspToUi::AirspyRateResult {
                source_id,
                id,
                current_hz,
                accepted,
            } => Some((source_id.0, id.0, current_hz, accepted)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(replies, [(1, 4, MINI_LOW, true), (1, 5, MINI_LOW, false)]);
    for command in [
        UiToDsp::Stop,
        UiToDsp::Start,
        select_source(2, SourceType::Network),
        select_source(3, SourceType::Airspy),
    ] {
        handle_command(&mut state, &tx, command);
        if state.source_type == SourceType::Airspy {
            assert_eq!(state.rates.configured, MINI_LOW);
            assert_eq!(state.sample_rate, MINI_LOW);
        } else {
            assert_eq!(state.rates.configured, 2_400_000.0);
        }
    }
    assert!(state.running);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn airspy_first_available_maps_the_original_preference_for_each_open() {
    let (mut state, tx, _) = setup();
    handle_command(&mut state, &tx, select_source(1, SourceType::Airspy));
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert_eq!(state.sample_rate, MINI_HIGH);
    handle_command(&mut state, &tx, UiToDsp::Stop);
    // The previous 6 MS/s is nearer 2.5 on the R2. The actual preference is 10.
    state.source_factory = Some(|_| {
        Box::new(MiniLikeSource {
            rate: 2_500_000.0,
            rates: &[10_000_000.0, 2_500_000.0],
        })
    });
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert!(state.running);
    assert_eq!(state.sample_rate, 10_000_000.0);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn airspy_restore_requires_two_valid_rates_and_a_stopped_receiver() {
    let (mut state, tx, _) = setup();
    let restore = |rtl_hz, airspy_hz| UiToDsp::RestoreSampleRates { rtl_hz, airspy_hz };
    let rates = |s: &DspState| (s.rates.rtl_hz, s.rates.airspy_hz);
    let original = (2_400_000.0, Some(10_000_000.0));
    assert_eq!(rates(&state), original);
    for invalid in [f64::NAN, f64::INFINITY, 0.0, -1.0] {
        handle_command(&mut state, &tx, restore(invalid, 3_000_000));
        assert_eq!(rates(&state), original);
    }
    handle_command(&mut state, &tx, restore(1_024_000.0, 0));
    assert_eq!(rates(&state), original);
    state.running = true;
    handle_command(&mut state, &tx, restore(1_024_000.0, 3_000_000));
    assert_eq!(rates(&state), original);
    state.running = false;
    handle_command(&mut state, &tx, restore(1_024_000.0, 3_000_000));
    assert_eq!(rates(&state), (1_024_000.0, Some(MINI_LOW)));
}

#[test]
fn airspy_source_switch_releases_orbcomm_before_applying_the_new_rate() {
    for running in [false, true] {
        let (mut state, tx, rx) = setup();
        handle_command(&mut state, &tx, select_source(1, SourceType::Network));
        if running {
            handle_command(&mut state, &tx, UiToDsp::Start);
        }
        handle_set_orbcomm_enabled(&mut state, &tx, true);
        assert!(state.orbcomm.enabled);
        let _ = drain(&rx);
        if !running {
            handle_command(&mut state, &tx, select_source(2, SourceType::Network));
            assert_eq!(state.rates.configured, 2_400_000.0);
            assert_eq!(state.frontend.decim_ratio(), 1);
            assert!(state.orbcomm.enabled);
        }
        handle_command(&mut state, &tx, select_source(3, SourceType::Airspy));
        let events = drain(&rx);
        let released = events
            .iter()
            .position(|m| matches!(m, DspToUi::OrbcommEnabledChanged(false)))
            .unwrap();
        // The release reports the rate it restored (#1060), so the new
        // receiver's rate is the last one reported.
        let changed = events
            .iter()
            .rposition(|m| matches!(m, DspToUi::SampleRateChanged(_)))
            .unwrap();
        assert!(released < changed, "{events:?}");
        assert!(!state.orbcomm.enabled);
        assert_eq!(
            state.rates.configured,
            if running { MINI_HIGH } else { 10_000_000.0 }
        );
        handle_command(&mut state, &tx, UiToDsp::Stop);
    }
}

/// Stopped, with the Airspy selected and `airspy_hz` as its saved rate.
/// The events so far are drained.
fn airspy_selected(airspy_hz: u32) -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = setup();
    for command in [
        UiToDsp::RestoreSampleRates {
            rtl_hz: OTHER_RATE,
            airspy_hz,
        },
        select_source(1, SourceType::Airspy),
    ] {
        handle_command(&mut state, &tx, command);
    }
    let _ = drain(&rx);
    (state, tx, rx)
}

/// A launch replays "no decimation" before Play, and Play then chooses the
/// ratio for the mode. The status bar kept the rate from before Play
/// (#1064).
#[test]
fn start_publishes_the_effective_rate_after_auto_decimation() {
    let (mut state, tx, rx) = airspy_selected(SAVED_R2_LOW);
    state.source_factory = Some(|_| {
        Box::new(MiniLikeSource {
            rate: R2_LOW,
            rates: &[R2_LOW, R2_HIGH],
        })
    });
    for command in [
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Nfm),
        UiToDsp::SetDecimation(1),
    ] {
        handle_command(&mut state, &tx, command);
    }
    let _ = drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::Start);

    assert_eq!(state.sample_rate, R2_LOW);
    assert_eq!(
        rates_reported(&drain(&rx)),
        [R2_LOW / NFM_DECIMATION_AT_R2_LOW]
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// A Mini has no 2.5 Msps and opens at 3 Msps. The status bar kept a
/// value derived from the rate that was asked for (#1064).
#[test]
fn start_publishes_the_rate_the_source_clamped_to() {
    let (mut state, tx, rx) = airspy_selected(SAVED_R2_LOW);

    handle_command(&mut state, &tx, UiToDsp::Start);

    assert_eq!(state.sample_rate, MINI_LOW);
    // The app starts in WFM.
    assert_eq!(rates_reported(&drain(&rx)), [MINI_LOW / WFM_DECIMATION]);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// The restart after a live switch reports the rate as a start does, and
/// no second time.
#[test]
fn a_live_source_switch_publishes_the_effective_rate_once() {
    let (mut state, tx, rx) = mini_playing();

    handle_command(&mut state, &tx, select_source(2, SourceType::Network));

    assert_eq!(state.sample_rate, OTHER_RATE);
    assert_eq!(rates_reported(&drain(&rx)), [OTHER_RATE / WFM_DECIMATION]);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// A Mini playing at its high rate, with the start-up events drained.
fn mini_playing() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = setup();
    handle_command(&mut state, &tx, select_source(1, SourceType::Airspy));
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert_eq!(state.sample_rate, MINI_HIGH);
    let _ = drain(&rx);
    (state, tx, rx)
}

#[test]
fn a_decimation_change_reports_the_new_rate_and_the_span() {
    let (mut state, tx, rx) = mini_playing();

    handle_command(&mut state, &tx, UiToDsp::SetDecimation(8));

    assert_eq!(last_report(&drain(&rx)), Some((MINI_HIGH / 8.0, MINI_HIGH)));
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn a_demod_mode_change_reports_the_new_rate_and_the_span() {
    let (mut state, tx, rx) = mini_playing();
    let wideband_rate = state.frontend.effective_sample_rate();

    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Nfm),
    );

    let narrowband_rate = state.frontend.effective_sample_rate();
    assert!(narrowband_rate < wideband_rate, "the mode changed the rate");
    assert_eq!(last_report(&drain(&rx)), Some((narrowband_rate, MINI_HIGH)));
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// A stopped Airspy in WFM whose saved rate is the R2's 10 Msps, which
/// the Mini that Play opens does not have. The state then holds that rate
/// and the decimation chosen for it.
fn mini_with_an_r2_rate_saved() -> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = airspy_selected(SAVED_R2_HIGH);
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Wfm),
    );
    assert_eq!(state.sample_rate, R2_HIGH);
    assert_eq!(state.frontend.decim_ratio(), WFM_DECIMATION_AT_R2_HIGH);
    (state, tx, rx)
}

/// ACARS saved the decimation with the rate it was chosen for. Its release
/// asked for that rate, the Mini gave 6 Msps, and the release applied the
/// ratio for 10 Msps to it: WFM ran at 187.5 kHz, below its IF rate (#1075).
#[test]
fn acars_release_recomputes_decimation_when_the_rate_was_clamped() {
    let (mut state, tx, rx) = mini_with_an_r2_rate_saved();
    for command in [UiToDsp::SetAcarsEnabled(true), UiToDsp::Start] {
        handle_command(&mut state, &tx, command);
    }
    assert_eq!(state.sample_rate, MINI_LOW, "the lock's rate on a Mini");
    let _ = drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(false));

    assert_eq!(state.sample_rate, MINI_HIGH);
    assert_eq!(state.frontend.decim_ratio(), WFM_DECIMATION_AT_MINI_HIGH);
    assert_eq!(state.rates.configured, MINI_HIGH);
    assert_eq!(
        last_report(&drain(&rx)),
        Some((
            MINI_HIGH / f64::from(WFM_DECIMATION_AT_MINI_HIGH),
            MINI_HIGH
        ))
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// The other half of the rule: at the rate it was chosen for, the ratio
/// from before the lock goes back, also one that the user set by hand.
#[test]
fn acars_release_keeps_a_manual_decimation_when_the_rate_matches() {
    let (mut state, tx, rx) = mini_playing();
    handle_command(&mut state, &tx, UiToDsp::SetDecimation(BY_HAND));
    let if_rate_hz = state.radio.demod_config().if_sample_rate;
    assert_ne!(auto_decimation_ratio(MINI_HIGH, if_rate_hz), BY_HAND);
    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(true));
    assert_eq!(state.sample_rate, MINI_LOW, "the lock's rate on a Mini");
    let _ = drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::SetAcarsEnabled(false));

    assert_eq!(state.sample_rate, MINI_HIGH);
    assert_eq!(state.frontend.decim_ratio(), BY_HAND);
    assert_eq!(
        last_report(&drain(&rx)),
        Some((MINI_HIGH / f64::from(BY_HAND), MINI_HIGH))
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// Orbcomm saved the ratio alone. It never touches the rate, but Play can
/// change the rate under it: the Mini opens at 6 Msps, and the release put
/// back the ratio for 10 Msps (#1075).
#[test]
fn orbcomm_release_recomputes_decimation_when_play_opened_another_rate() {
    let (mut state, tx, rx) = mini_with_an_r2_rate_saved();
    handle_set_orbcomm_enabled(&mut state, &tx, true);
    handle_command(&mut state, &tx, UiToDsp::Start);
    assert!(state.orbcomm.enabled);
    assert_eq!(state.sample_rate, MINI_HIGH, "a Mini has no 10 Msps");
    let _ = drain(&rx);

    handle_set_orbcomm_enabled(&mut state, &tx, false);

    assert_eq!(state.frontend.decim_ratio(), WFM_DECIMATION_AT_MINI_HIGH);
    assert_eq!(
        last_report(&drain(&rx)),
        Some((
            MINI_HIGH / f64::from(WFM_DECIMATION_AT_MINI_HIGH),
            MINI_HIGH
        ))
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// At the rate it was chosen for, Orbcomm's release puts the ratio back,
/// also one that the user set by hand.
#[test]
fn orbcomm_release_keeps_a_manual_decimation_when_the_rate_matches() {
    let (mut state, tx, rx) = mini_playing();
    handle_command(&mut state, &tx, UiToDsp::SetDecimation(BY_HAND));
    let if_rate_hz = state.radio.demod_config().if_sample_rate;
    assert_ne!(auto_decimation_ratio(MINI_HIGH, if_rate_hz), BY_HAND);
    handle_set_orbcomm_enabled(&mut state, &tx, true);
    assert_eq!(state.frontend.decim_ratio(), LOCKED_DECIMATION);
    let _ = drain(&rx);

    handle_set_orbcomm_enabled(&mut state, &tx, false);

    assert_eq!(state.frontend.decim_ratio(), BY_HAND);
    assert_eq!(
        last_report(&drain(&rx)),
        Some((MINI_HIGH / f64::from(BY_HAND), MINI_HIGH))
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// Orbcomm armed before Play holds the frontend at ratio 1, because its
/// decoder needs the whole span. Play then chose the automatic ratio for
/// the opened rate over the lock's, which left the decoder a fraction of
/// the span until Decode was switched off and on (#901).
#[test]
fn play_keeps_the_ratio_of_an_orbcomm_lock_armed_while_stopped() {
    let (mut state, tx, rx) = mini_with_an_r2_rate_saved();
    handle_set_orbcomm_enabled(&mut state, &tx, true);
    assert_eq!(state.frontend.decim_ratio(), LOCKED_DECIMATION);
    let _ = drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::Start);

    assert!(state.orbcomm.enabled);
    assert_eq!(state.sample_rate, MINI_HIGH, "a Mini has no 10 Msps");
    assert_eq!(state.frontend.decim_ratio(), LOCKED_DECIMATION);
    assert_eq!(last_report(&drain(&rx)), Some((MINI_HIGH, MINI_HIGH)));
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

/// A Stop releases the lock as the switch does. The ratio from before the
/// lock is back afterwards, also one that was set by hand.
#[test]
fn a_stop_releases_the_orbcomm_lock_to_the_ratio_from_before_it() {
    let (mut state, tx, rx) = mini_playing();
    handle_command(&mut state, &tx, UiToDsp::SetDecimation(BY_HAND));
    handle_set_orbcomm_enabled(&mut state, &tx, true);
    assert_eq!(state.frontend.decim_ratio(), LOCKED_DECIMATION);
    let _ = drain(&rx);

    handle_command(&mut state, &tx, UiToDsp::Stop);

    assert!(!state.orbcomm.enabled && state.orbcomm.pre_decim.is_none());
    assert_eq!(state.frontend.decim_ratio(), BY_HAND);
}

/// Without a lock, Play still chooses the ratio for the opened rate.
#[test]
fn play_without_a_lock_chooses_the_ratio_for_the_opened_rate() {
    let (mut state, tx, rx) = mini_with_an_r2_rate_saved();

    handle_command(&mut state, &tx, UiToDsp::Start);

    assert_eq!(state.sample_rate, MINI_HIGH);
    assert_eq!(state.frontend.decim_ratio(), WFM_DECIMATION_AT_MINI_HIGH);
    assert_eq!(
        last_report(&drain(&rx)),
        Some((
            MINI_HIGH / f64::from(WFM_DECIMATION_AT_MINI_HIGH),
            MINI_HIGH
        ))
    );
    handle_command(&mut state, &tx, UiToDsp::Stop);
}

#[test]
fn rtl_tcp_recording_refusal_keeps_the_stream_but_honors_the_saved_index_on_switch() {
    let (mut state, tx, rx) = setup();
    handle_command(&mut state, &tx, select_source(1, SourceType::RtlTcp));
    handle_command(&mut state, &tx, UiToDsp::Start);
    let wav = temp_wav("rtl-tcp-rate-lock");
    state.recording.iq_writer = Some(WavWriter::new(&wav.path(), 2_400_000, IQ_CHANNELS).unwrap());
    handle_command(&mut state, &tx, rate_request(0, 1_024_000.0));
    assert_eq!(state.sample_rate, 2_400_000.0);
    assert_eq!(state.rates.configured, 2_400_000.0);
    assert!(
        rx.try_iter()
            .any(|e| matches!(e, DspToUi::Error(m) if m.contains("recording")))
    );
    handle_command(&mut state, &tx, select_source(2, SourceType::Airspy));
    assert_eq!(state.sample_rate, MINI_HIGH);
    handle_command(&mut state, &tx, select_source(3, SourceType::RtlTcp));
    assert_eq!(state.rates.configured, 1_024_000.0);
    assert_eq!(state.sample_rate, 1_024_000.0);
    handle_command(&mut state, &tx, UiToDsp::Stop);
}
