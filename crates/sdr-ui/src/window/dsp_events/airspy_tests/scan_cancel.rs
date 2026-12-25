//! Delayed manual, scan and satellite replies on the GTK thread.

use super::*;

fn scan_before_manual_reply(
    ctx: &TuneCtx,
    rx: &mpsc::Receiver<UiToDsp>,
) -> (gtk4::Button, u64, u64) {
    let panels = sidebar::build_panels();
    let overlay = adw::ToastOverlay::new();
    wefax::connect_wefax_panel(&panels, &ctx.state, ctx, &overlay);
    save_source_device_index(&ctx.state.config, DEVICE_AIRSPY);
    ctx.state.is_running.set(true);
    let manual = manual_request(ctx, rx, 107_000_000);
    let button = &panels.wefax.handles.scan_now;
    button.emit_clicked();
    let Ok(UiToDsp::TryWefaxTune { id, .. }) = rx.try_recv() else {
        unreachable!("expected first scan tune");
    };
    (button.clone(), manual, id)
}

fn take_tunes(rx: &mpsc::Receiver<UiToDsp>) -> Vec<f64> {
    rx.try_iter()
        .filter_map(|msg| match msg {
            UiToDsp::Tune { freq_hz, .. } => Some(freq_hz),
            _ => None,
        })
        .collect()
}

fn override_tune(ctx: &TuneCtx, hz: f64) -> u64 {
    assert!(crate::window::apply_manual_tune(
        hz,
        "manual override",
        &ctx.state,
        &ctx.scanner_force_disable,
        &ctx.status_bar,
        &ctx.spectrum_handle,
        &ctx.radio_panel,
    ));
    ctx.state.airspy_request.get().unwrap().id
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_acceptance_clears_only_the_matching_request() {
    adw::init().expect("GTK display");
    let (ctx, _rx) = receiver();
    let state = &ctx.state;
    save_source_device_index(&state.config, DEVICE_AIRSPY);
    state.dispatch_tune(107_000_000.0);
    let first = state.airspy_request.get().unwrap();
    state.dispatch_tune(107_000_000.0);
    state.note_vfo_request(-250.0);
    let retry = state.airspy_request.get().unwrap();
    on_airspy_tune_accepted(&ctx, first.id);
    assert_eq!(state.airspy_request.get(), Some(retry));
    on_airspy_tune_accepted(&ctx, retry.id);
    assert_eq!(state.airspy_request.get(), None);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn cancel_scan_before_airspy_rejection_restores_only_the_confirmed_tune() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    on_airspy_tune_accepted(&ctx, manual - 1);
    button.emit_clicked();
    assert!(!button.is_sensitive());
    assert!(rx.try_recv().is_err());
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    // The successful scan zeroed the previous VFO before its reply.
    on_vfo_offset_changed(&ctx, 0.0);
    wefax::finish_tune(&ctx, scan, Ok(())).expect("first channel accepted");
    let commands = rx.try_iter().collect::<Vec<_>>();
    assert!(
        matches!(
            commands.as_slice(),
            [
                UiToDsp::ResetWefaxDecoder,
                UiToDsp::Tune {
                    freq_hz: 100_000_000.0,
                    ..
                },
                UiToDsp::SetBandwidth(_),
                UiToDsp::SetVfoOffset(500.0),
            ]
        ),
        "{commands:?}"
    );
    assert!(!ctx.state.wefax_enabled.get());
    on_vfo_offset_changed(&ctx, 500.0);
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn cancelled_airspy_scan_never_retunes_if_the_first_channel_was_refused() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    assert!(wefax::finish_tune(&ctx, scan, Err("busy".into())).is_err());
    assert!(rx.try_recv().is_err());
    assert!(!ctx.state.wefax_enabled.get());
    assert!(button.is_sensitive());
    assert_display(&ctx, 100_000_000.0, 500.0, 100_000_500);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn cancel_scan_restores_an_accepted_airspy_tune_once_and_immediately_if_confirmed() {
    adw::init().expect("GTK display");
    for confirmed in [true, false] {
        let (ctx, rx) = receiver();
        let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
        if confirmed {
            on_airspy_tune_accepted(&ctx, manual);
        }
        button.emit_clicked();
        assert_eq!(ctx.state.wefax_enabled.get(), !confirmed);
        if !confirmed {
            assert!(rx.try_recv().is_err());
            on_airspy_tune_accepted(&ctx, manual);
            wefax::finish_tune(&ctx, scan - 1, Ok(())).unwrap();
            assert!(rx.try_recv().is_err(), "stale scan reply");
            wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
        }
        assert_eq!(take_tunes(&rx), [107_000_000.0]);
        assert!(!ctx.state.wefax_enabled.get());
        assert!(button.is_sensitive());
        wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
        assert!(rx.try_recv().is_err(), "already restored");
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn pending_airspy_cancellation_yields_to_a_confirmed_manual_tune() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    let replacement = override_tune(&ctx, 108_000_000.0);
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    let latest = override_tune(&ctx, 109_000_000.0);
    on_airspy_tune_accepted(&ctx, replacement);
    assert_eq!(ctx.state.airspy_request.get().unwrap().id, latest);
    on_airspy_tune_rejected(&ctx, latest, 109_000_000.0, 108_000_000.0, 0.0);
    assert_eq!(take_tunes(&rx), [108_000_000.0, 109_000_000.0]);
    assert_eq!(ctx.state.center_frequency.get(), 108_000_000.0);
    assert!(!ctx.state.wefax_enabled.get());
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn failed_manual_override_cannot_strand_the_receiver_on_a_scan_channel() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    let replacement = override_tune(&ctx, 108_000_000.0);
    ctx.state.note_vfo_request(-250.0);
    on_airspy_tune_accepted(&ctx, manual);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert_eq!(take_tunes(&rx), [108_000_000.0]);
    on_airspy_tune_accepted(&ctx, manual);
    on_airspy_tune_rejected(&ctx, replacement, 108_000_000.0, 4_235_000.0, 0.0);
    assert_eq!(take_tunes(&rx), [107_000_000.0]);
    assert_display(&ctx, 107_000_000.0, 0.0, 107_000_000);
    assert!(!ctx.state.recorder_waiting());
    assert!(!ctx.state.wefax_enabled.get());
}

fn request_pass_at_last_tick(ctx: &TuneCtx, rx: &mpsc::Receiver<UiToDsp>) {
    use crate::sidebar::satellites_recorder::{default_tune, synthetic_meteor_m2_3, test_time};
    // This is the final eligible tick. The next tick is already at LOS.
    let now = test_time();
    let pass = synthetic_meteor_m2_3(now, -599, 600, 75.0);
    assert!(!ctx.state.recorder_waiting());
    let original = wefax::original_tune(&ctx.state, 3_100.0, 0.0);
    let saved = crate::sidebar::satellites_recorder::SavedTune {
        freq_hz: original.center_hz,
        vfo_offset_hz: original.vfo_offset_hz,
        airspy_request: original.airspy_request,
        ..default_tune()
    };
    let actions = ctx
        .state
        .auto_recorder
        .borrow_mut()
        .tick(now, &[pass], true, false, 25.0, saved);
    crate::window::satellites::dispatch_start(&ctx.state, actions, &|_| {
        unreachable!("pending handoff")
    });
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::TrySatelliteTune(_))));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn satellite_takes_over_on_time_and_keeps_only_an_accepted_airspy_override() {
    use crate::sidebar::satellites_recorder::State;
    adw::init().expect("GTK display");
    for (scan_ok, accepted) in [(true, true), (true, false), (false, true), (false, false)] {
        let (ctx, rx) = receiver();
        let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
        button.emit_clicked();
        let replacement = override_tune(&ctx, 108_000_000.0);
        ctx.state.note_vfo_request(-250.0);
        assert_eq!(take_tunes(&rx), [108_000_000.0]);

        if scan_ok {
            on_airspy_tune_accepted(&ctx, manual);
            wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
            request_pass_at_last_tick(&ctx, &rx);
        } else {
            // The pass already owns a snapshot when both replies arrive.
            request_pass_at_last_tick(&ctx, &rx);
            on_airspy_tune_accepted(&ctx, manual);
            assert!(wefax::finish_tune(&ctx, scan, Err("busy".into())).is_err());
        }
        if accepted {
            on_airspy_tune_accepted(&ctx, replacement);
        } else {
            let held = if scan_ok { 4_235_000.0 } else { 107_000_000.0 };
            on_airspy_tune_rejected(&ctx, replacement, 108_000_000.0, held, 0.0);
            assert_eq!(ctx.state.wefax_enabled.get(), scan_ok);
        }
        assert!(rx.try_recv().is_err(), "no competing restore");
        let recorder = ctx.state.auto_recorder.borrow();
        let State::BeforePass { saved_tune, .. } = recorder.state() else {
            unreachable!("recorder must already be armed");
        };
        let expected = if accepted {
            (108_000_000.0, -250.0)
        } else {
            (107_000_000.0, 0.0)
        };
        assert_eq!((saved_tune.freq_hz, saved_tune.vfo_offset_hz), expected);
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn spectrum_gesture_after_cancel_follows_the_confirmed_airspy_center() {
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    ctx.state.note_vfo_request(750.0);
    on_airspy_tune_accepted(&ctx, manual);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 750.0);
    assert!(
        rx.try_iter()
            .any(|msg| matches!(msg, UiToDsp::SetVfoOffset(750.0)))
    );
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn pending_airspy_cancellation_yields_to_a_satellite_handoff() {
    use crate::state::SatelliteHandoff;
    adw::init().expect("GTK display");
    let (ctx, rx) = receiver();
    let (button, manual, scan) = scan_before_manual_reply(&ctx, &rx);
    button.emit_clicked();
    ctx.state
        .satellite_handoff
        .replace(SatelliteHandoff::Waiting(Vec::new()));
    on_airspy_tune_rejected(&ctx, manual, 107_000_000.0, 100_000_000.0, 500.0);
    wefax::finish_tune(&ctx, scan, Ok(())).unwrap();
    assert!(rx.try_recv().is_err(), "no competing restore");
    ctx.state
        .satellite_handoff
        .replace(SatelliteHandoff::Confirmed);
    wefax::begin_satellite_pass(&ctx.state);
    assert!(!ctx.state.wefax_enabled.get());
    assert!(ctx.state.satellite_owns_receiver());
    assert!(rx.try_recv().is_err());
}
