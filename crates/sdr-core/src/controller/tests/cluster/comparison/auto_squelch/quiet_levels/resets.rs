//! What empties the table of quiet levels.
use super::*;
use crate::controller::tests::recording_acars::RecordingSource;
use crate::messages::{AgcType, AirspyUnit, GainEdit, GainEditId};

fn airspy(edit: GainEdit) -> UiToDsp {
    UiToDsp::SetAirspyGain {
        id: GainEditId(1),
        edit,
    }
}

/// The commands that move the level of a channel.
const LEVEL_CHANGES: [(SourceType, fn() -> UiToDsp); 9] = [
    (SourceType::RtlSdr, || UiToDsp::SetGain(20.0)),
    (SourceType::RtlSdr, || UiToDsp::SetDirectSampling(2)),
    (SourceType::RtlSdr, || UiToDsp::SetOffsetTuning(true)),
    (SourceType::Airspy, || airspy(GainEdit::Step(3))),
    (SourceType::Airspy, || UiToDsp::SetDcBlocking(false)),
    (SourceType::Airspy, || UiToDsp::SetIqCorrection(true)),
    (SourceType::Airspy, || UiToDsp::SetNbEnabled(true)),
    (SourceType::Airspy, || UiToDsp::SetNbLevel(7.0)),
    (SourceType::Airspy, || UiToDsp::SetDecimation(1)),
];

#[test]
fn a_decimation_that_is_refused_does_not_reset_the_table() {
    let mut scan = Scan::start(SourceType::Airspy, BLOCK).warm();
    assert_eq!(scan.known(), 2);
    let ratio = scan.rig.state.frontend.decim_ratio();
    scan.rig.command(UiToDsp::SetDecimation(0));
    assert_eq!(scan.rig.state.frontend.decim_ratio(), ratio);
    assert_eq!(scan.known(), 2);
}

#[test]
fn a_gain_change_resets_the_table() {
    for (device, change) in LEVEL_CHANGES {
        let mut scan = Scan::start(device, BLOCK);
        if matches!(change(), UiToDsp::SetNbLevel(_)) {
            scan.rig.command(UiToDsp::SetNbEnabled(true));
        }
        let mut scan = scan.warm();
        assert!(scan.hears(replay::Modulation::Steady(VOICE_HZ)));
        assert_eq!(scan.known(), 2);
        scan.rig.command(change());
        assert_eq!(scan.known(), 0, "{:?}", change());
        // The call goes on.
        for _ in 0..20 {
            let gate = scan.rig.state.radio.if_chain();
            assert!(gate.squelch_ready() && gate.squelch_open());
            assert!(!scan.rig.state.scan.muted, "{:?}", change());
            read_block(&mut scan.rig);
        }
        // What the gate knows is from both settings.
        scan.lock_out(OFFSET);
        assert_eq!(scan.known(), 0, "{:?}", change());
        scan.read_until(200, |scan| scan.known() > 0);
        scan.rig.command(change());
        assert_eq!(scan.known(), 1, "sent again: {:?}", change());
    }
}

type Switch = fn(bool) -> UiToDsp;

/// The gain controls of the receivers.
const AGC_SWITCHES: [(SourceType, Switch); 3] = [
    (SourceType::RtlSdr, UiToDsp::SetAgc),
    (SourceType::RtlSdr, UiToDsp::SetRtlAgc),
    (SourceType::Airspy, |on| {
        airspy(GainEdit::Agc(if on {
            AgcType::Hardware
        } else {
            AgcType::Off
        }))
    }),
];

/// They move the level at any time, and no command tells.
#[test]
fn nothing_is_remembered_while_the_receiver_controls_its_gain() {
    for (device, switch) in AGC_SWITCHES {
        let on = switch(true);
        let channels = [OFFSET, -OFFSET, 0];
        let mut scan = Scan::start_on(device, BLOCK, 0.0, &channels).warm();
        assert!(scan.hears(replay::Modulation::Steady(VOICE_HZ)));
        scan.rig.command(switch(true));
        assert_eq!(scan.known(), 0, "{on:?}");
        // The call goes on.
        for _ in 0..20 {
            let gate = scan.rig.state.radio.if_chain();
            assert!(gate.squelch_ready() && gate.squelch_open(), "{on:?}");
            read_block(&mut scan.rig);
        }
        scan.lock_out(OFFSET);
        for _ in 0..3 {
            assert!(!scan.rig.state.radio.if_chain().squelch_ready(), "{on:?}");
            let settling = sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS as usize;
            assert!(scan.leave_channel(200) > settling, "{on:?}");
            assert_eq!(scan.known(), 0, "{on:?}");
        }
        scan.rig.command(switch(false));
        assert_eq!(scan.known(), 0, "{on:?}");
        scan.read_until(200, |scan| scan.known() > 0);
    }
}

/// The setting of a receiver that is not in use says nothing.
#[test]
fn the_gain_control_of_another_receiver_does_not_matter() {
    for device in [SourceType::Airspy, SourceType::RtlSdr] {
        let mut scan = Scan::start(device, BLOCK);
        let state = &mut scan.rig.state;
        if device == SourceType::Airspy {
            state.rtl.tuner_agc_auto = true;
            state.rtl.agc_enabled = true;
        } else {
            state.gain.airspy.agc = AgcType::Hardware;
        }
        scan.warm();
    }
}

/// What no command of the test above changes.
#[test]
fn each_setting_that_moves_the_level_resets_the_table() {
    let serial = std::num::NonZeroU64::MIN;
    let changes: [fn(&mut DspState); 4] = [
        |state| state.sample_rate *= 2.0,
        |state| state.converter_offset_hz = 120e6,
        |state| state.rtl.tuner_gain_index = Some(1),
        |state| {
            let units = &mut state.bias.preferences.airspy;
            units.insert(std::num::NonZeroU64::MIN);
        },
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let mut scan = Scan::start(SourceType::Airspy, BLOCK);
        scan.rig.state.airspy.unit = AirspyUnit::Serial(serial);
        let mut scan = scan.warm();
        scan.rig.command(UiToDsp::SetVolume(0.5));
        assert_eq!(scan.known(), 2);
        change(&mut scan.rig.state);
        scan.rig.command(UiToDsp::SetVolume(0.5));
        assert_eq!(scan.known(), 0, "change {n}");
    }
}

/// It can be another unit with the same settings.
#[test]
fn a_new_source_resets_the_table() {
    let mut scan = start_visit(RTL_RATE, 24_000, None, Mode::Sequential, QUIET_NOISE);
    let known = |scan: &Visit| scan.rig.state.scan.levels.known_channels();
    for _ in 0..200 {
        if known(&scan) == 0 {
            scan.quiet_block();
        }
    }
    scan.rig.command(UiToDsp::Stop);
    assert_eq!(known(&scan), 1);
    scan.rig.state.source_factory = Some(|_| Box::<RecordingSource>::default());
    scan.rig.command(UiToDsp::Start);
    assert!(scan.rig.state.source.is_some());
    assert_eq!(scan.rig.state.sample_rate, RTL_RATE);
    assert_eq!(known(&scan), 0);
}

/// The server can have another receiver by now.
#[test]
fn a_new_connection_to_a_server_resets_the_table() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut scan = Scan::start(SourceType::RtlTcp, BLOCK).warm();
    scan.rig.state.network.host = "127.0.0.1".into();
    scan.rig.state.network.port = server.local_addr().unwrap().port();
    scan.rig.command(UiToDsp::SetVolume(0.5));
    assert_eq!(scan.known(), 2);
    scan.rig.command(UiToDsp::RetryRtlTcpNow);
    assert_eq!(scan.known(), 0);
    scan.rig.command(UiToDsp::Stop);
}
