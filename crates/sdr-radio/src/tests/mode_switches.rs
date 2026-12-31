//! The IF switches the caller sets once — manual squelch, auto-squelch, noise
//! blanker, FM IF noise reduction — across modes that do and do not allow them
//! (#1240, #1242).
use super::*;

/// One IF switch, a mode that allows it and one that does not.
struct Switch {
    name: &'static str,
    allowed: DemodMode,
    refused: DemodMode,
    set: fn(&mut RadioModule, bool),
    live: fn(&RadioModule) -> bool,
}

const SQUELCH: Switch = Switch {
    name: "squelch",
    allowed: DemodMode::Nfm,
    refused: DemodMode::Cw,
    set: RadioModule::set_squelch_enabled,
    live: |radio| radio.if_chain().squelch_enabled(),
};
const AUTO_SQUELCH: Switch = Switch {
    name: "auto-squelch",
    allowed: DemodMode::Nfm,
    refused: DemodMode::Cw,
    set: RadioModule::set_auto_squelch_enabled,
    live: |radio| radio.if_chain().auto_squelch_enabled(),
};
const NOISE_BLANKER: Switch = Switch {
    name: "noise blanker",
    allowed: DemodMode::Am,
    refused: DemodMode::Nfm,
    set: RadioModule::set_nb_enabled,
    live: |radio| radio.if_chain().nb_enabled(),
};
const FM_IF_NR: Switch = Switch {
    name: "FM IF noise reduction",
    allowed: DemodMode::Nfm,
    refused: DemodMode::Am,
    set: RadioModule::set_fm_if_nr_enabled,
    live: |radio| radio.if_chain().fm_if_nr_enabled(),
};
const SWITCHES: [Switch; 4] = [SQUELCH, AUTO_SQUELCH, NOISE_BLANKER, FM_IF_NR];

fn radio_in(mode: DemodMode) -> RadioModule {
    let mut radio = RadioModule::with_default_rate().expect("radio");
    enter(&mut radio, mode);
    radio
}

fn enter(radio: &mut RadioModule, mode: DemodMode) {
    radio.set_mode(mode).expect("mode");
}

/// Switched on, `switch` is off in the mode that refuses it and on again
/// after it, with no further call.
fn assert_returns(switch: &Switch) {
    let mut radio = radio_in(switch.allowed);
    (switch.set)(&mut radio, true);
    enter(&mut radio, switch.refused);
    assert!(!(switch.live)(&radio), "{}: not allowed", switch.name);
    enter(&mut radio, switch.allowed);
    assert!((switch.live)(&radio), "{}: did not return", switch.name);
}

#[test]
fn a_manual_squelch_returns_after_a_mode_that_does_not_allow_it() {
    assert_returns(&SQUELCH);
}

#[test]
fn a_noise_blanker_returns_after_a_mode_that_does_not_allow_it() {
    assert_returns(&NOISE_BLANKER);
}

#[test]
fn an_fm_if_noise_reduction_returns_after_a_mode_that_does_not_allow_it() {
    assert_returns(&FM_IF_NR);
}

#[test]
fn a_switch_that_is_off_stays_off_across_modes() {
    for switch in &SWITCHES {
        let mut never_set = radio_in(switch.allowed);
        let mut switched_off = radio_in(switch.allowed);
        (switch.set)(&mut switched_off, true);
        (switch.set)(&mut switched_off, false);
        for radio in [&mut never_set, &mut switched_off] {
            for mode in [switch.refused, switch.allowed] {
                enter(radio, mode);
                assert!(!(switch.live)(radio), "{} in {mode:?}", switch.name);
            }
        }
    }
}

/// A second mode that allows each switch, in the order of [`SWITCHES`].
const ALSO_ALLOWED: [DemodMode; 4] = [DemodMode::Am, DemodMode::Am, DemodMode::Usb, DemodMode::Wfm];

#[test]
fn a_switch_that_is_on_stays_on_between_modes_that_allow_it() {
    for (switch, other) in SWITCHES.iter().zip(ALSO_ALLOWED) {
        let mut radio = radio_in(switch.allowed);
        (switch.set)(&mut radio, true);
        for mode in [other, switch.allowed] {
            enter(&mut radio, mode);
            assert!((switch.live)(&radio), "{} in {mode:?}", switch.name);
        }
    }
}

/// A setter applies its own switch, and no other: with all four on, setting
/// one of them again, on or off, leaves the other three on.
#[test]
fn setting_one_switch_leaves_the_others_as_they_are() {
    // AM refuses the FM IF noise reduction and NFM the noise blanker, so a
    // setter that switches a refused one on shows as well.
    for mode in [DemodMode::Am, DemodMode::Nfm] {
        for (index, switch) in SWITCHES.iter().enumerate() {
            for on in [true, false] {
                let mut radio = radio_in(DemodMode::Usb);
                for other in &SWITCHES {
                    (other.set)(&mut radio, true);
                }
                enter(&mut radio, mode);
                let before = SWITCHES.map(|other| (other.live)(&radio));
                (switch.set)(&mut radio, on);
                for (i, other) in SWITCHES.iter().enumerate().filter(|(i, _)| *i != index) {
                    let (set, name) = (switch.name, other.name);
                    let live = (other.live)(&radio);
                    assert_eq!(live, before[i], "{set} to {on} moved {name} in {mode:?}");
                }
            }
        }
    }
}

/// A bookmark recall sends the mode first and the switches after it.
#[test]
fn a_switch_set_in_a_mode_that_does_not_allow_it_waits_for_one_that_does() {
    for switch in &SWITCHES {
        let mut radio = radio_in(switch.refused);
        (switch.set)(&mut radio, true);
        assert!(!(switch.live)(&radio), "{}: acts at once", switch.name);
        for (mode, live) in [
            (switch.allowed, true),
            (switch.refused, false),
            (switch.allowed, true),
            (switch.refused, false),
        ] {
            enter(&mut radio, mode);
            assert_eq!((switch.live)(&radio), live, "{} in {mode:?}", switch.name);
        }
        (switch.set)(&mut radio, false);
        enter(&mut radio, switch.allowed);
        assert!(!(switch.live)(&radio), "{}: switched off", switch.name);
    }
}

#[test]
fn the_mode_already_in_force_and_a_failed_change_leave_the_switches_on() {
    for switch in &SWITCHES {
        let mut radio = radio_in(switch.allowed);
        (switch.set)(&mut radio, true);
        enter(&mut radio, switch.allowed);
        assert!((switch.live)(&radio), "{}: same mode", switch.name);

        // An invalid cached detector setting fails the mode rebuild.
        radio.ctcss_threshold = f32::NAN;
        assert!(radio.set_mode(switch.refused).is_err());
        assert!((switch.live)(&radio), "{}: failed change", switch.name);
    }
}

/// Blocks that leave auto-squelch in the middle of its calibration.
const CALIBRATING_BLOCKS: u32 = sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS / 2;
/// Blocks after which it reports measured decisions.
const SETTLED_BLOCKS: u32 = sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS + 1;

/// A radio in NFM with auto-squelch on that has heard `blocks` of a tone.
fn auto_squelch_after(blocks: u32) -> RadioModule {
    const BLOCK: usize = 256;
    const AMPLITUDE: f32 = 0.05;
    let mut radio = radio_in(DemodMode::Nfm);
    radio.set_auto_squelch_enabled(true);
    let input = fm_tone_iq(BLOCK, AMPLITUDE);
    let mut output = vec![Stereo::default(); radio.max_output_samples(BLOCK)];
    for _ in 0..blocks {
        radio.process(&input, &mut output).expect("a block");
    }
    radio
}

#[test]
fn auto_squelch_is_switched_off_by_a_mode_that_does_not_allow_squelch() {
    let mut radio = auto_squelch_after(SETTLED_BLOCKS);
    enter(&mut radio, SQUELCH.refused);
    assert!(!radio.if_chain().squelch_active());
}

#[test]
fn auto_squelch_returns_after_a_mode_that_does_not_allow_it() {
    let mut radio = auto_squelch_after(SETTLED_BLOCKS);
    assert!(radio.if_chain().squelch_ready(), "calibrated before");
    enter(&mut radio, SQUELCH.refused);
    enter(&mut radio, SQUELCH.allowed);
    assert!(radio.if_chain().auto_squelch_enabled(), "did not return");
    assert!(!radio.if_chain().squelch_enabled(), "manual stays off");
    let tracker = radio.if_chain().squelch_diagnostic();
    assert_eq!(tracker.settle_count, 0, "calibrates again");
}

#[test]
fn auto_squelch_the_user_switched_off_stays_off_across_mode_changes() {
    let mut radio = auto_squelch_after(SETTLED_BLOCKS);
    radio.set_auto_squelch_enabled(false);
    for mode in [SQUELCH.refused, SQUELCH.allowed] {
        enter(&mut radio, mode);
        assert!(!radio.if_chain().auto_squelch_enabled(), "{mode:?}");
    }
}

/// The caller's own "on" starts the calibration again, also while it is on,
/// as it always has.
#[test]
fn auto_squelch_switched_on_again_calibrates_again() {
    let mut radio = auto_squelch_after(SETTLED_BLOCKS);
    radio.set_auto_squelch_enabled(true);
    let tracker = radio.if_chain().squelch_diagnostic();
    assert_eq!(tracker.settle_count, 0);
}

/// The engine restarts the calibration on a retune by itself. A mode change
/// must not add a restart of its own.
#[test]
fn a_change_between_two_modes_with_squelch_keeps_the_auto_squelch_state() {
    for blocks in [CALIBRATING_BLOCKS, SETTLED_BLOCKS] {
        let mut radio = auto_squelch_after(blocks);
        let before = format!("{:?}", radio.if_chain().squelch_diagnostic());
        for mode in [DemodMode::Am, DemodMode::Wfm, DemodMode::Nfm] {
            enter(&mut radio, mode);
            let after = format!("{:?}", radio.if_chain().squelch_diagnostic());
            assert_eq!(after, before, "{mode:?}");
        }
    }
}
