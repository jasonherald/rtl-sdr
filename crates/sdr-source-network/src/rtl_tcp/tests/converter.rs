use super::*;

#[test]
fn listener_drops_the_previous_controllers_tune_on_restore() {
    let mut controller = RtlTcpSource::new("127.0.0.1", UNUSED_TEST_PORT);
    controller.tune(4_235_000.0).unwrap();
    let snapshot = controller.rtl_tcp_sticky_snapshot().unwrap();
    assert_ne!(snapshot.replay_mask, 0);
    let config = RtlTcpConfig {
        requested_role: Role::Listen,
        ..RtlTcpConfig::default()
    };
    let mut listener = RtlTcpSource::with_config("127.0.0.1", UNUSED_TEST_PORT, config);
    listener.rtl_tcp_restore_sticky_snapshot(&snapshot);
    listener.set_converter_offset(-20_000_000.0).unwrap();
    listener.tune(4_235_000.0).unwrap();
    assert_eq!(listener.rtl_tcp_sticky_snapshot().unwrap().replay_mask, 0);
    assert!(listener.tune(f64::NAN).is_err());
    assert!(controller.set_converter_offset(-20_000_000.0).is_err());
}

#[test]
fn converter_tracks_display_hz_without_accumulating_in_replay() {
    let mut source = RtlTcpSource::new("127.0.0.1", UNUSED_TEST_PORT);
    let wire = |s: &RtlTcpSource| s.rtl_tcp_sticky_snapshot().unwrap().last_center_freq_hz;
    source.set_converter_offset(120_000_000.0).unwrap();
    assert_eq!(source.rtl_tcp_sticky_snapshot().unwrap().replay_mask, 0);
    source.tune(4_235_000.0).unwrap();
    assert_eq!(wire(&source), 124_235_000);
    source.tune(4_235_001.0).unwrap();
    assert_eq!(wire(&source), 124_235_001);
    source.set_converter_offset(125_000_000.0).unwrap();
    assert_eq!(wire(&source), 129_235_001);
    for offset in [f64::NAN, f64::INFINITY, -5_000_000.0, f64::from(u32::MAX)] {
        assert!(source.set_converter_offset(offset).is_err());
        assert_eq!(wire(&source), 129_235_001);
    }
    assert!(source.tune(f64::from(u32::MAX)).is_err());
    assert!(source.tune(-1.0).is_err());
    assert_eq!(wire(&source), 129_235_001);
    source.tune(4_235_002.0).unwrap();
    assert_eq!(wire(&source), 129_235_002);
    source.set_converter_offset(0.0).unwrap();
    assert_eq!(wire(&source), 4_235_002);
    source.set_converter_offset(-1_000_000.0).unwrap();
    assert_eq!(wire(&source), 3_235_002);
}

#[test]
fn converter_keeps_fractional_rf_and_restores_hardware_snapshots_verbatim() {
    let mut src = RtlTcpSource::new("127.0.0.1", UNUSED_TEST_PORT);
    src.set_converter_offset(120_000_000.25).unwrap();
    src.tune(4_235_000.375).unwrap();
    assert_eq!(
        src.rtl_tcp_sticky_snapshot().unwrap().last_center_freq_hz,
        124_235_001
    );
    src.set_converter_offset(120_000_000.0).unwrap();
    let snapshot = src.rtl_tcp_sticky_snapshot().unwrap();
    assert_eq!(snapshot.last_center_freq_hz, 124_235_000);

    let mut fresh = RtlTcpSource::new("127.0.0.1", UNUSED_TEST_PORT);
    fresh.set_converter_offset(120_000_000.0).unwrap();
    fresh.rtl_tcp_restore_sticky_snapshot(&snapshot);
    assert_eq!(fresh.rtl_tcp_sticky_snapshot().unwrap(), snapshot);
    fresh.set_converter_offset(125_000_000.0).unwrap();
    assert_eq!(
        fresh.rtl_tcp_sticky_snapshot().unwrap().last_center_freq_hz,
        129_235_000
    );
    fresh.set_center_freq_hz(130_000_000).unwrap();
    fresh.set_converter_offset(0.0).unwrap();
    assert_eq!(
        fresh.rtl_tcp_sticky_snapshot().unwrap().last_center_freq_hz,
        5_000_000
    );
}
