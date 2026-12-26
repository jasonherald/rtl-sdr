use super::*;
use sdr_sat::{ISS_NORAD_ID, ImagingProtocol, METEOR_M2_3_NORAD_ID, METEOR_M2_4_NORAD_ID};

#[test]
fn recording_filters_skip_disabled_sstv_and_record_overlapping_meteor() {
    let now = test_time();
    let mut iss = synthetic_meteor_m2_3(now, 0, 600, 55.0);
    iss.satellite = "ISS (ZARYA)".into();
    let meteor = synthetic_meteor_m2_3(now, 2, 600, 55.0);
    let mut recorder = AutoRecorder::new();
    recorder.filters.protocols = vec![ImagingProtocol::Lrpt];
    let actions = recorder.tick(
        now,
        &[iss, meteor],
        true,
        true,
        DEFAULT_MIN_ELEV_DEG,
        default_tune(),
    );
    assert!(matches!(
        actions.first(),
        Some(Action::StartAutoRecord {
            norad_id: METEOR_M2_3_NORAD_ID,
            protocol: ImagingProtocol::Lrpt,
            ..
        })
    ));
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::StartAutoAudioRecord(_)))
    );
}

#[test]
fn recording_filters_apply_each_norad_override_before_the_protocol_default() {
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 0, 600, 55.0);
    let mut other = pass.clone();
    other.satellite = "METEOR-M2 4".into();
    let mut recorder = AutoRecorder::new();
    recorder
        .filters
        .overrides
        .insert(METEOR_M2_3_NORAD_ID, false);
    recorder
        .filters
        .overrides
        .insert(METEOR_M2_4_NORAD_ID, true);
    assert!(tick(&mut recorder, now, &pass, true, false).is_empty());
    recorder.filters.protocols.clear();
    let actions = tick(&mut recorder, now, &other, true, false);
    assert!(matches!(
        actions.first(),
        Some(Action::StartAutoRecord {
            norad_id: METEOR_M2_4_NORAD_ID,
            ..
        })
    ));
}

#[test]
fn recording_filters_cannot_bypass_master_quality_or_decoder_support() {
    let now = test_time();
    let mut pass = synthetic_meteor_m2_3(now, 0, 600, 55.0);
    pass.satellite = "ISS (ZARYA)".into();
    let mut recorder = AutoRecorder::new();
    recorder.filters.overrides.insert(ISS_NORAD_ID, true);
    assert!(tick(&mut recorder, now, &pass, false, false).is_empty());
    let mut unsupported = AutoRecorder::with_supported_protocols(&[ImagingProtocol::Lrpt]);
    unsupported.filters = recorder.filters.clone();
    assert!(tick(&mut unsupported, now, &pass, true, false).is_empty());
    pass.max_elevation_deg = DEFAULT_MIN_ELEV_DEG - 1.0;
    assert!(tick(&mut recorder, now, &pass, true, false).is_empty());
    assert!(matches!(recorder.state(), State::Idle));
}

#[test]
fn recording_filters_edited_after_arming_only_affect_subsequent_passes() {
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, 0, 600, 55.0);
    let mut recorder = AutoRecorder::new();
    tick(&mut recorder, now, &pass, true, false);
    recorder.filters.protocols.clear();
    tick(
        &mut recorder,
        now + SignedDuration::from_secs(SETTLE_SECS),
        &pass,
        true,
        false,
    );
    assert!(matches!(recorder.state(), State::Recording { .. }));
    recorder
        .filters
        .overrides
        .insert(METEOR_M2_3_NORAD_ID, false);
    let finish = tick(&mut recorder, pass.end, &pass, true, false);
    assert!(matches!(finish.first(), Some(Action::SaveLrptPass { .. })));
    let restore = tick(&mut recorder, pass.end, &pass, true, false);
    assert!(matches!(restore.as_slice(), [Action::RestoreTune(_)]));
    let next = synthetic_meteor_m2_3(pass.end, 1, 600, 55.0);
    assert!(tick(&mut recorder, pass.end, &next, true, false).is_empty());
}
