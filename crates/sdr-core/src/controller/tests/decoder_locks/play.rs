//! Play is what chooses the frontend's decimation. A lock engaged before it
//! has to release to the ratio that Play chose, and a lock without a Play
//! in between to the ratio it found (#1219).
use super::*;

/// The decimation that Play chooses for NFM at the R2's full rate.
const NFM_DECIMATION_AT_FULL_RATE: u32 = 128;
/// What the launch replays for "None" in the decimation selector.
const NO_DECIMATION: u32 = 1;

/// Set `ratio` while stopped, switch a decoder on, press Play and switch
/// the decoder off, in NFM and in WFM. The receiver has to end at the ratio
/// that Play alone would have chosen for the mode.
fn assert_release_after_play_gives_plays_ratio(ratio: u32, decoder: fn(bool) -> UiToDsp) {
    for (mode, plays_ratio) in [
        (sdr_types::DemodMode::Nfm, NFM_DECIMATION_AT_FULL_RATE),
        (sdr_types::DemodMode::Wfm, WFM_DECIMATION_AT_FULL_RATE),
    ] {
        let (mut state, tx, rx) = stopped(|_| Box::new(r2()));
        for command in [
            UiToDsp::SetDemodMode(mode),
            UiToDsp::SetDecimation(ratio),
            decoder(true),
            UiToDsp::Start,
        ] {
            handle_command(&mut state, &tx, command);
        }
        let events = drain(&rx);
        assert!(state.running, "{mode:?}: {events:?}");
        assert!(
            state.acars.pre_lock.is_some() || state.orbcomm.pre_decim.is_some(),
            "{mode:?}: {events:?}"
        );
        assert_eq!(state.frontend.decim_ratio(), LOCKED_DECIMATION, "{mode:?}");

        handle_command(&mut state, &tx, decoder(false));

        assert_eq!(geometry(&state), (R2_FULL_RATE_HZ, plays_ratio), "{mode:?}");
        assert_eq!(
            report_before_reply(&drain(&rx)),
            Some((R2_FULL_RATE_HZ / f64::from(plays_ratio), R2_FULL_RATE_HZ)),
            "{mode:?}"
        );
        handle_command(&mut state, &tx, UiToDsp::Stop);
    }
}

/// The launch replays "no decimation", which Play alone replaces. The lock
/// saved it and gave it back, so the receiver ran undecimated (#1219).
#[test]
fn orbcomm_armed_before_play_releases_to_the_ratio_play_would_choose() {
    assert_release_after_play_gives_plays_ratio(NO_DECIMATION, UiToDsp::SetOrbcommEnabled);
}

/// The same for ACARS, with a ratio set by hand while stopped (#1219).
#[test]
fn acars_armed_before_play_releases_to_the_ratio_play_would_choose() {
    assert_release_after_play_gives_plays_ratio(USER_DECIMATION, UiToDsp::SetAcarsEnabled);
}

/// Play is what replaces a ratio. Without one, a lock gives back what it
/// found, also a ratio set by hand while stopped.
#[test]
fn a_lock_released_without_a_play_gives_back_the_ratio_it_found() {
    for decoder in [UiToDsp::SetAcarsEnabled, UiToDsp::SetOrbcommEnabled] {
        let (mut state, tx, rx) = stopped(|_| Box::new(r2()));
        handle_command(&mut state, &tx, UiToDsp::SetDecimation(USER_DECIMATION));
        handle_command(&mut state, &tx, decoder(true));
        let events = drain(&rx);
        assert_eq!(
            state.frontend.decim_ratio(),
            LOCKED_DECIMATION,
            "{events:?}"
        );

        handle_command(&mut state, &tx, decoder(false));

        let events = drain(&rx);
        assert_eq!(geometry(&state), user_geometry(), "{events:?}");
    }
}

/// A Play that fails chose nothing, also when the receiver had opened and
/// only the rebuild after it failed. The lock still gives back the ratio
/// it found.
#[test]
fn a_play_that_fails_leaves_the_ratio_an_orbcomm_lock_found() {
    let (mut state, tx, rx) = stopped(|_| Box::new(r2()));
    handle_command(&mut state, &tx, UiToDsp::SetDecimation(USER_DECIMATION));
    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    let _ = drain(&rx);
    // Only the VFO rebuild reads the bandwidth, and it cannot build a
    // channel filter with no width, so Play fails after the open.
    let bandwidth = std::mem::replace(&mut state.channel.bandwidth, 0.0);

    handle_command(&mut state, &tx, UiToDsp::Start);

    let events = drain(&rx);
    assert!(!state.running, "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DspToUi::Error(message) if message.contains("RxVfo build"))),
        "{events:?}"
    );
    state.channel.bandwidth = bandwidth;

    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(false));

    let events = drain(&rx);
    assert_eq!(geometry(&state), user_geometry(), "{events:?}");
}
