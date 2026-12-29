use super::*;
use crate::doppler_tracker::DopplerTracker;
use crate::messages::UiToDsp;
use sdr_sat::{GroundStation, ISS_NORAD_ID, ISS_SSTV_DOWNLINK_HZ, SatelliteCatalog, TleCache};
use std::sync::{Arc, mpsc};

fn seed_iss(cache: &TleCache) {
    // ISS fixture from the satellite crate's TLE cache tests, near epoch.
    std::fs::write(
        cache.cache_path(ISS_NORAD_ID),
        concat!(
            "1 25544U 98067A   20194.88670927  .00002728  00000-0  61021-4 0  9996\n",
            "2 25544  51.6442 211.4001 0001234  92.7501 270.5089 15.49538275234275\n",
        ),
    )
    .unwrap();
}

#[test]
fn satellite_overrides_doppler_candidate_uses_effective_carrier() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(TleCache::with_dir(dir.path().to_owned()));
    seed_iss(&cache);
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({
        "satellite_overrides":{"25544":{"downlink_hz":145_800_000}}
    }));
    let catalog = SatelliteCatalog::new(&config.satellite_overrides());
    let station = GroundStation::new(37.77, -122.42, 10.0);
    let when = "2020-07-12T21:19:00Z".parse().unwrap();
    let candidates = |hz| overhead_candidates(&station, when, hz, &cache, &catalog);
    let matches = candidates(145_800_000.0);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].satellite.downlink_hz, 145_800_000);
    let old = f64::from(u32::try_from(ISS_SSTV_DOWNLINK_HZ).unwrap());
    assert!(candidates(old).is_empty());
    let mut tracker = crate::doppler_tracker::DopplerTracker::default();
    assert!(tracker.set_active(Some(matches[0].satellite)));
    assert!(!tracker.set_active(Some(candidates(145_800_000.0)[0].satellite)));
    assert_eq!(tracker.active().unwrap().downlink_hz, 145_800_000);
}

// Choose a time during an actual predicted pass, away from the peak
// where the radial velocity (and thus the requested correction) vanishes.
fn rising_iss(cache: &TleCache, carrier_hz: u64) -> (jiff::Timestamp, f64) {
    let (one, two) = cache.cached_tle_for(ISS_NORAD_ID).unwrap();
    let iss = sdr_sat::Satellite::from_tle("ISS (ZARYA)", &one, &two).unwrap();
    let station = GroundStation::new(37.77, -122.42, 10.0);
    let from = "2020-07-12T21:19:00Z".parse().unwrap();
    let to = "2020-07-13T21:19:00Z".parse().unwrap();
    let passes = sdr_sat::upcoming_passes(&station, &iss, from, to, 0.0).unwrap();
    let pass = passes.iter().find(|p| p.max_elevation_deg > 15.0).unwrap();
    let when = pass.start.checked_add(Duration::from_secs(60)).unwrap();
    let track = sdr_sat::track(&station, &iss, when).unwrap();
    assert!(track.elevation_deg > 0.0);
    (
        when,
        track.doppler_shift_hz(f64::from(u32::try_from(carrier_hz).unwrap())),
    )
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn gtk_satellite_overrides_trigger_and_recompute_use_the_configured_carrier() {
    libadwaita::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(TleCache::with_dir(dir.path().to_owned()));
    seed_iss(&cache);
    let (now, expected) = rising_iss(&cache, 145_800_000);
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({
        "satellite_overrides":{"25544":{"downlink_hz":145_800_000}}
    }));
    let (tx, rx) = mpsc::channel();
    let state = AppState::new_shared(tx, Arc::new(config));
    state.doppler_tracker.replace(DopplerTracker::new(true));
    let panel = sidebar::satellites_panel::build_satellites_panel();
    panel.lat_row.set_value(37.77);
    panel.lon_row.set_value(-122.42);
    panel.alt_row.set_value(10.0);
    let bar = Rc::new(crate::status_bar::build_status_bar());
    state.is_running.set(true);
    let trigger = |hz| {
        state.center_frequency.set(hz);
        let _ = doppler_trigger_tick(&panel, &cache, &state, &bar, now);
    };
    let preset = f64::from(u32::try_from(ISS_SSTV_DOWNLINK_HZ).unwrap());
    trigger(preset);
    assert!(state.doppler_tracker.borrow().active().is_none());
    trigger(145_800_000.0);
    assert_eq!(
        state.doppler_tracker.borrow().active().unwrap().downlink_hz,
        145_800_000
    );

    let missing = Arc::new(TleCache::with_dir(dir.path().join("empty")));
    let _ = doppler_recompute_tick(&panel, &missing, &state, &bar, now);
    assert!(rx.try_recv().is_err());
    let _ = doppler_recompute_tick(&panel, &cache, &state, &bar, now);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(hz)) if (hz - expected).abs() < 1e-6));
    assert!(state.finish_vfo_request());
    trigger(preset);
    assert!(state.doppler_tracker.borrow().active().is_none());
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(0.0))));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn gtk_scanner_pauses_doppler_on_and_off_the_downlink() {
    libadwaita::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(TleCache::with_dir(dir.path().to_owned()));
    seed_iss(&cache);
    let (now, _) = rising_iss(&cache, ISS_SSTV_DOWNLINK_HZ);
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let (tx, rx) = mpsc::channel();
    let state = AppState::new_shared(tx, Arc::new(config));
    let panels = sidebar::build_panels();
    let panel = &panels.satellites;
    panel.lat_row.set_value(37.77);
    panel.lon_row.set_value(-122.42);
    panel.alt_row.set_value(10.0);
    let bar = Rc::new(crate::status_bar::build_status_bar());
    wire_doppler_master_switch(&panels, &state, &bar);
    panel.doppler_switch.set_active(true);
    state.is_running.set(true);
    let downlink = f64::from(u32::try_from(ISS_SSTV_DOWNLINK_HZ).unwrap());
    let tick = |hz| {
        state.center_frequency.set(hz);
        let _ = doppler_trigger_tick(panel, &cache, &state, &bar, now);
        let _ = doppler_recompute_tick(panel, &cache, &state, &bar, now);
    };
    state.last_dispatched_vfo_offset_hz.set(500.0);
    tick(downlink);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(_))));
    assert!(state.finish_vfo_request());
    panels.scanner.master_switch.set_active(true);
    tick(146_520_000.0);
    assert_eq!(
        state.doppler_tracker.borrow().user_reference_offset_hz(),
        500.0
    );
    panel.doppler_switch.set_active(false);
    panel.doppler_switch.set_active(true);
    state.last_dispatched_vfo_offset_hz.set(0.0);
    tick(downlink);
    assert!(state.doppler_tracker.borrow().active().is_none());
    assert!(rx.try_recv().is_err());
    panels.scanner.master_switch.set_active(false);
    tick(downlink);
    assert_eq!(
        state.doppler_tracker.borrow().user_reference_offset_hz(),
        0.0
    );
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(_))));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn doppler_engage_after_manual_tune_starts_from_zero() {
    use crate::window::{DspToUi, dsp_events};
    libadwaita::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(TleCache::with_dir(dir.path().to_owned()));
    seed_iss(&cache);
    let (now, expected) = rising_iss(&cache, ISS_SSTV_DOWNLINK_HZ);
    let panel = sidebar::satellites_panel::build_satellites_panel();
    panel.lat_row.set_value(37.77);
    panel.lon_row.set_value(-122.42);
    panel.alt_row.set_value(10.0);

    for device in [
        sidebar::source_panel::DEVICE_AIRSPY,
        sidebar::source_panel::DEVICE_RTLSDR,
    ] {
        let (ctx, rx) =
            dsp_events::test_support::manual_tune_from_offset(ISS_SSTV_DOWNLINK_HZ, device);
        let state = &ctx.state;
        state.doppler_tracker.replace(DopplerTracker::new(true));
        state.is_running.set(true);
        if let Some(request) = state.pending_tune.get() {
            dsp_events::handle_dsp_message(
                DspToUi::TuneResult {
                    id: request.id,
                    result: Ok(()),
                },
                &ctx,
            );
        }
        // Never seed a pass from the old offset while waiting for the VFO reply.
        let _ = doppler_trigger_tick(&panel, &cache, state, &ctx.status_bar, now);
        assert!(state.doppler_tracker.borrow().active().is_none());
        assert!(rx.try_recv().is_err());
        dsp_events::handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
        let _ = doppler_trigger_tick(&panel, &cache, state, &ctx.status_bar, now);
        let tracker = state.doppler_tracker.borrow();
        assert_eq!(tracker.active().unwrap().norad_id, ISS_NORAD_ID);
        assert_eq!(tracker.user_reference_offset_hz(), 0.0);
        drop(tracker);
        let _ = doppler_recompute_tick(&panel, &cache, state, &ctx.status_bar, now);
        assert!(
            matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(hz)) if (hz - expected).abs() < 1e-6)
        );
        assert!(rx.try_recv().is_err());
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn doppler_does_not_repeat_an_unchanged_clamped_target() {
    use crate::window::{DspToUi, dsp_events};
    libadwaita::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(TleCache::with_dir(dir.path().to_owned()));
    seed_iss(&cache);
    let (now, expected) = rising_iss(&cache, ISS_SSTV_DOWNLINK_HZ);
    let (ctx, rx) = dsp_events::test_support::manual_tune_from_offset(
        ISS_SSTV_DOWNLINK_HZ,
        sidebar::source_panel::DEVICE_RTLSDR,
    );
    let state = &ctx.state;
    state.doppler_tracker.replace(DopplerTracker::new(true));
    state.is_running.set(true);
    let panel = sidebar::satellites_panel::build_satellites_panel();
    panel.lat_row.set_value(37.77);
    panel.lon_row.set_value(-122.42);
    panel.alt_row.set_value(10.0);
    dsp_events::handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
    let _ = doppler_trigger_tick(&panel, &cache, state, &ctx.status_bar, now);
    let tick = || doppler_recompute_tick(&panel, &cache, state, &ctx.status_bar, now);
    let _ = tick();
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(hz)) if (hz - expected).abs() < 1e-6));
    let clamped = expected / 2.0;
    dsp_events::handle_dsp_message(DspToUi::VfoOffsetChanged(clamped), &ctx);
    assert_eq!(state.last_dispatched_vfo_offset_hz.get(), clamped);
    assert!(!state.vfo_pending());
    let _ = tick();
    assert!(rx.try_recv().is_err());
    // A center tune at the same frequency invalidates the rate limit.
    state.dispatch_tune(state.center_frequency.get());
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::Tune { .. })));
    dsp_events::handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
    let _ = tick();
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(hz)) if (hz - expected).abs() < 1e-6));
}
