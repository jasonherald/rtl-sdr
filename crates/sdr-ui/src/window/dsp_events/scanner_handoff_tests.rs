//! Reproduce #1084 by holding the DSP messages until after a new UI request.
use super::*;
use crate::messages::{ScannerTune, UiToDsp};
use crate::sidebar::source_panel::{DEVICE_AIRSPY, save_source_device_index};
use crate::window::{ScannerForceDisable, apply_manual_tune};
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::DemodMode;
use std::sync::mpsc;

const HOP: u32 = 146_520_000;
const MANUAL: u32 = 162_550_000;

fn scanning() -> (DspEventCtx, mpsc::Receiver<UiToDsp>) {
    adw::init().unwrap();
    let (mut tune, rx) = test_support::receiver();
    let panels = sidebar::build_panels();
    save_source_device_index(&tune.state.config, DEVICE_AIRSPY);
    tune.scanner_force_disable = Rc::new(ScannerForceDisable {
        master_switch: panels.scanner.master_switch.downgrade(),
        toast_overlay: glib::WeakRef::new(),
    });
    tune.radio_panel = panels.radio.clone();
    tune.bandwidth_row = panels.radio.bandwidth_row.clone();
    crate::window::scanner::connect_scanner_panel(
        &panels,
        &tune.state,
        &tune.state.config,
        &tune.spectrum_handle,
        &adw::ToastOverlay::new(),
    );
    crate::window::radio::connect_radio_panel(&panels, &tune.state, &tune.scanner_force_disable);
    panels.scanner.master_switch.set_active(true);
    assert!(
        rx.try_iter()
            .any(|cmd| matches!(cmd, UiToDsp::SetScannerEnabled(true)))
    );
    (test_support::dispatcher(tune, &panels), rx)
}

fn hop(freq: u32) -> DspToUi {
    named_hop(freq, "Simplex")
}

fn named_hop(freq: u32, name: &str) -> DspToUi {
    DspToUi::ScannerActiveChannelChanged {
        key: Some(sdr_scanner::ChannelKey {
            name: name.into(),
            frequency_hz: u64::from(freq),
        }),
        freq_hz: u64::from(freq),
        name: name.into(),
        demod_mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: Some(CtcssMode::Tone(123.0)),
        voice_squelch: Some(VoiceSquelchMode::Snr { threshold_db: 8.0 }),
    }
}

fn stopped() -> DspToUi {
    DspToUi::ScannerStopped(snapshot())
}

fn snapshot() -> ScannerTune {
    ScannerTune {
        center_hz: f64::from(HOP),
        vfo_hz: 0.0,
        mode: DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: CtcssMode::Tone(123.0),
        ctcss_sustained: false,
        voice_squelch: VoiceSquelchMode::Snr { threshold_db: 8.0 },
        voice_squelch_open: false,
    }
}

fn manual(ctx: &DspEventCtx, rx: &mpsc::Receiver<UiToDsp>) -> u64 {
    ctx.freq_selector.set_frequency(u64::from(MANUAL));
    assert!(apply_manual_tune(
        f64::from(MANUAL),
        "manual tune",
        &ctx.state,
        &ctx.tune_ctx.scanner_force_disable,
        &ctx.status_bar,
        &ctx.spectrum_handle,
        &ctx.radio_panel
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    rx.try_iter()
        .find_map(|msg| match msg {
            UiToDsp::Tune { id, .. } => Some(id),
            _ => None,
        })
        .expect("manual tune")
}

fn assert_center(ctx: &DspEventCtx, hz: u32) {
    assert_eq!(ctx.state.center_frequency.get(), f64::from(hz));
    assert_eq!(ctx.freq_selector.frequency(), u64::from(hz));
    assert_eq!(ctx.spectrum_handle.center_frequency(), f64::from(hz));
    assert_eq!(
        ctx.status_bar.frequency_label.label(),
        spectrum::frequency_axis::format_frequency(f64::from(hz))
    );
    assert!(ctx.state.scanner_target.borrow().is_none());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_does_not_overwrite_a_newer_manual_tune() {
    let (ctx, rx) = scanning();
    ctx.state.note_vfo_request(60_000.0);
    handle_dsp_message(DspToUi::VfoOffsetChanged(60_000.0), &ctx);
    let id = manual(&ctx, &rx);
    handle_dsp_message(DspToUi::VfoOffsetAdjusted(0.0), &ctx);
    handle_dsp_message(hop(HOP), &ctx);
    assert_center(&ctx, MANUAL);
    handle_dsp_message(stopped(), &ctx);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 0.0);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 0.0);
    assert_mode(&ctx, DemodMode::Nfm, 12_500.0);
    assert_eq!(
        sidebar::RadioPanel::ctcss_mode_from_index(ctx.radio_panel.ctcss_row.selected()),
        CtcssMode::Tone(123.0)
    );
    assert_eq!(ctx.radio_panel.voice_squelch_threshold_row.value(), 8.0);
    assert!(rx.try_recv().is_err(), "mirrors must not issue commands");
    handle_dsp_message(DspToUi::AirspyTuneAccepted { id }, &ctx);
    handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
    assert!(!ctx.state.vfo_pending());
    assert_center(&ctx, MANUAL);
    assert!(ctx.state.airspy_request.get().is_none());
}

fn assert_mode(ctx: &DspEventCtx, mode: DemodMode, bandwidth: f64) {
    assert_eq!(ctx.state.demod_mode.get(), mode);
    assert_eq!(
        header::demod_selector::index_to_demod_mode(ctx.demod_dropdown.selected()),
        Some(mode)
    );
    assert_eq!(ctx.radio_panel.bandwidth_row.value(), bandwidth);
    assert!(
        ctx.status_bar
            .demod_label
            .label()
            .starts_with(header::demod_mode_label(mode))
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_leaves_the_airspy_rejection_path_intact() {
    let (ctx, rx) = scanning();
    let id = manual(&ctx, &rx);
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_center(&ctx, MANUAL);
    handle_dsp_message(
        DspToUi::AirspyTuneRejected {
            id,
            requested_hz: f64::from(MANUAL),
            center_hz: f64::from(HOP),
            vfo_hz: 0.0,
        },
        &ctx,
    );
    handle_dsp_message(DspToUi::VfoOffsetChanged(0.0), &ctx);
    assert!(!ctx.state.vfo_pending());
    assert_center(&ctx, HOP);
    assert_mode(&ctx, DemodMode::Nfm, 12_500.0);
    assert!(ctx.state.airspy_request.get().is_none());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_preserves_satellite_mode_and_doppler() {
    let (ctx, rx) = scanning();
    let sat = *sdr_sat::KNOWN_SATELLITES
        .iter()
        .find(|s| s.norad_id == sdr_sat::ISS_NORAD_ID)
        .unwrap();
    let tune = crate::window::build_tune_to_satellite(&ctx.tune_ctx);
    tune(sat.downlink_hz, DemodMode::Nfm, 18_000);
    let tracker = &ctx.state.doppler_tracker;
    assert!(tracker.borrow_mut().set_active(Some(sat)));
    tracker.borrow_mut().set_user_reference_offset_hz(275.0);
    ctx.state.dispatch_vfo_offset(975.0);
    ctx.spectrum_handle.set_vfo_offset(975.0);
    assert!(
        rx.try_iter()
            .any(|m| matches!(m, UiToDsp::SetVfoOffset(975.0)))
    );
    handle_dsp_message(DspToUi::VfoOffsetAdjusted(0.0), &ctx);
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_center(&ctx, sat.downlink_hz.try_into().unwrap());
    assert_mode(&ctx, DemodMode::Nfm, 18_000.0);
    assert_eq!(tracker.borrow().active().unwrap().norad_id, sat.norad_id);
    assert_eq!(tracker.borrow().user_reference_offset_hz(), 275.0);
    assert_eq!(ctx.state.last_dispatched_vfo_offset_hz.get(), 975.0);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 975.0);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_cannot_replace_bookmark_profile_or_skip_an_unchanged_mode() {
    let (ctx, rx) = scanning();
    let mode = DemodMode::Wfm;
    ctx.demod_dropdown
        .set_selected(header::demod_selector::demod_mode_to_index(mode).unwrap());
    let mut bookmark = sidebar::navigation_panel::Bookmark::new("FM", 99_500_000, mode, 150_000.0);
    bookmark.ctcss_mode = Some(CtcssMode::Off);
    bookmark.voice_squelch_mode = Some(VoiceSquelchMode::Off);
    crate::window::tune_to_target(
        &ctx.tune_ctx,
        bookmark.frequency,
        mode,
        bookmark.bandwidth,
        "bookmark",
    );
    crate::window::navigation::restore_bookmark_profile(
        &bookmark,
        &ctx.state,
        &ctx.radio_panel,
        &ctx.gain_row,
        &ctx.agc_row,
        &ctx.volume_button,
    );
    let cmds: Vec<_> = rx.try_iter().collect();
    assert!(
        matches!(
            &cmds[..],
            [
                UiToDsp::SetScannerEnabled(false),
                UiToDsp::Tune { .. },
                UiToDsp::SetDemodMode(DemodMode::Wfm),
                UiToDsp::SetBandwidth(150_000.0),
                ..
            ]
        ),
        "{cmds:?}"
    );
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_center(&ctx, 99_500_000);
    assert_mode(&ctx, mode, 150_000.0);
    assert_eq!(ctx.radio_panel.ctcss_row.selected(), 0);
    assert_eq!(ctx.radio_panel.voice_squelch_row.selected(), 0);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_stays_retired_across_rapid_restarts() {
    let (ctx, _rx) = scanning();
    let sw = &ctx.scanner_panel.master_switch;
    handle_dsp_message(hop(145_500_000), &ctx);
    assert!(ctx.scanner_panel.lockout_row.is_visible());
    for _ in 0..2 {
        sw.set_active(false);
        assert!(ctx.state.scanner_target.borrow().is_none());
        assert!(!ctx.scanner_panel.lockout_row.is_visible());
        assert_eq!(
            ctx.scanner_panel.active_channel_row.subtitle().as_deref(),
            Some(sidebar::scanner_panel::ACTIVE_CHANNEL_PLACEHOLDER)
        );
        sw.set_active(true);
    }
    let old = ctx.state.center_frequency.get();
    for _ in 0..2 {
        handle_dsp_message(hop(HOP), &ctx);
        handle_dsp_message(DspToUi::ScannerEmptyRotation, &ctx);
        handle_dsp_message(stopped(), &ctx);
        assert!(sw.is_active());
        assert_eq!(ctx.state.center_frequency.get(), old);
        assert!(ctx.state.scanner_target.borrow().is_none());
    }
    handle_dsp_message(hop(MANUAL), &ctx);
    assert_eq!(ctx.state.center_frequency.get(), f64::from(MANUAL));
    assert!(ctx.state.scanner_target.borrow().is_some());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_is_the_actual_tune_on_an_ordinary_stop() {
    let (ctx, _rx) = scanning();
    let sat = sdr_sat::KNOWN_SATELLITES[0];
    assert!(ctx.state.doppler_tracker.borrow_mut().set_active(Some(sat)));
    ctx.scanner_panel.master_switch.set_active(false);
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert!(ctx.state.doppler_tracker.borrow().active().is_none());
    assert_center(&ctx, HOP);
    assert_mode(&ctx, DemodMode::Nfm, 12_500.0);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_preserves_an_already_confirmed_satellite_tune() {
    let (ctx, rx) = scanning();
    ctx.state
        .satellite_handoff
        .replace(crate::state::SatelliteHandoff::Confirmed);
    let tune = crate::window::build_tune_to_satellite(&ctx.tune_ctx);
    tune(437_550_000, DemodMode::Nfm, 18_000);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    assert!(!rx.try_iter().any(|cmd| matches!(cmd, UiToDsp::Tune { .. })));
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_center(&ctx, 437_550_000);
    assert_mode(&ctx, DemodMode::Nfm, 18_000.0);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_keeps_an_edited_voice_threshold_in_the_selected_units() {
    let (ctx, rx) = scanning();
    let mode = VoiceSquelchMode::Syllabic { threshold: 0.25 };
    let idx = sidebar::RadioPanel::voice_squelch_index_from_mode(mode);
    let mut previous = hop(145_500_000);
    if let DspToUi::ScannerActiveChannelChanged { voice_squelch, .. } = &mut previous {
        *voice_squelch = Some(VoiceSquelchMode::Syllabic { threshold: 0.15 });
    }
    handle_dsp_message(previous, &ctx);
    assert_eq!(ctx.radio_panel.voice_squelch_row.selected(), idx);
    assert!(
        rx.try_recv().is_err(),
        "a current hop should only mirror the gates"
    );
    manual(&ctx, &rx);
    ctx.radio_panel.voice_squelch_threshold_row.set_value(0.25);
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVoiceSquelchMode(m)) if m == mode));
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_eq!(ctx.radio_panel.voice_squelch_row.selected(), idx);
    assert_eq!(ctx.radio_panel.voice_squelch_threshold_row.value(), 0.25);
    assert_eq!(
        sidebar::RadioPanel::ctcss_mode_from_index(ctx.radio_panel.ctcss_row.selected()),
        CtcssMode::Tone(123.0)
    );
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_preserves_gate_edges_before_the_stop_reply() {
    let (ctx, rx) = scanning();
    ctx.scanner_panel.master_switch.set_active(false);
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(DspToUi::CtcssSustainedChanged(true), &ctx);
    handle_dsp_message(DspToUi::VoiceSquelchOpenChanged(true), &ctx);
    handle_dsp_message(
        DspToUi::ScannerStopped(ScannerTune {
            ctcss_sustained: true,
            voice_squelch_open: true,
            ..snapshot()
        }),
        &ctx,
    );
    for row in [
        &ctx.radio_panel.ctcss_status_row,
        &ctx.radio_panel.voice_squelch_status_row,
    ] {
        assert!(
            row.subtitle()
                .is_some_and(|text| text.ends_with("gate open"))
        );
    }
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_keeps_independent_bandwidth_and_offset_edits() {
    let (ctx, rx) = scanning();
    handle_dsp_message(hop(145_500_000), &ctx);
    ctx.radio_panel.bandwidth_row.set_value(16_000.0);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetBandwidth(16_000.0))));
    ctx.state.note_vfo_request(1_250.0);
    ctx.spectrum_handle.set_vfo_offset(1_250.0);
    handle_dsp_message(DspToUi::VfoOffsetAdjusted(0.0), &ctx);
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_mode(&ctx, DemodMode::Nfm, 16_000.0);
    assert_eq!(ctx.state.center_frequency.get(), f64::from(HOP));
    assert_eq!(ctx.freq_selector.frequency(), u64::from(HOP) + 1_250);
    assert_eq!(ctx.spectrum_handle.vfo_offset_hz(), 1_250.0);
    assert!(rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_is_reconciled_when_the_restart_has_no_channels() {
    let (ctx, _rx) = scanning();
    let sw = &ctx.scanner_panel.master_switch;
    let old = ctx.state.center_frequency.get();
    sw.set_active(false);
    sw.set_active(true);
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    assert_eq!(ctx.state.center_frequency.get(), old);
    handle_dsp_message(DspToUi::ScannerEmptyRotation, &ctx);
    assert!(!sw.is_active());
    handle_dsp_message(stopped(), &ctx);
    assert_center(&ctx, HOP);
    assert_mode(&ctx, DemodMode::Nfm, 12_500.0);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_scanner_hop_passes_only_the_inherited_voice_gate_to_a_replacement() {
    let (ctx, rx) = scanning();
    let sw = &ctx.scanner_panel.master_switch;
    sw.set_active(false);
    sw.set_active(true);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(true))
    ));
    handle_dsp_message(hop(HOP), &ctx);
    handle_dsp_message(stopped(), &ctx);
    let mut next = hop(MANUAL);
    if let DspToUi::ScannerActiveChannelChanged { voice_squelch, .. } = &mut next {
        *voice_squelch = None;
    }
    handle_dsp_message(next, &ctx);
    assert_eq!(ctx.state.center_frequency.get(), f64::from(MANUAL));
    assert_eq!(
        ctx.radio_panel.voice_squelch_row.selected(),
        sidebar::RadioPanel::voice_squelch_index_from_mode(snapshot().voice_squelch)
    );
    assert_eq!(ctx.radio_panel.voice_squelch_threshold_row.value(), 8.0);
    assert!(rx.try_recv().is_err());
    sw.set_active(false);
    // The successful replacement consumed the deferred hop. A plain
    // stop with no other missed event must not repaint these controls.
    handle_dsp_message(stopped(), &ctx);
    assert_center(&ctx, MANUAL);
}

fn simplex_visit() -> std::sync::Arc<sdr_transcription::TranscriptChannel> {
    std::sync::Arc::new(sdr_transcription::TranscriptChannel {
        name: "Simplex".into(),
        frequency_hz: HOP.into(),
        switched_at: std::time::UNIX_EPOCH,
    })
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn delayed_transcript_uses_its_visit_even_after_a_quiet_hop() {
    use sdr_transcription::TranscriptionEvent;

    let (ctx, _rx) = scanning();
    let panel = sidebar::build_transcript_panel(&ctx.state.config);
    let buf = panel.text_view.buffer();
    let log = || buf.text(&buf.start_iter(), &buf.end_iter(), false);
    let (tx, results) = mpsc::channel();
    let mut render = crate::window::transcript::test_event_drain(&panel, results);
    let line = |channel, text: &str| {
        tx.send(TranscriptionEvent::Text {
            timestamp: "12:34:56".into(),
            text: text.into(),
            channel,
        })
        .unwrap();
    };
    handle_dsp_message(hop(HOP), &ctx);
    let first = Some(simplex_visit());
    line(first.clone(), "delayed");
    handle_dsp_message(named_hop(MANUAL, "Quiet"), &ctx);
    assert_eq!(ctx.state.center_frequency.get(), f64::from(MANUAL));
    render();
    let time = jiff::Timestamp::UNIX_EPOCH.to_zoned_datetime(jiff::tz::TimeZone::system());
    let marker = format!("─── {} · Simplex ───\n", time.strftime("%H:%M:%S"));
    assert_eq!(log().as_str(), format!("{marker}[12:34:56] delayed\n"));
    line(first.clone(), "same visit");
    render();
    assert_eq!(log().matches(&marker).count(), 1);
    buf.set_text("");
    line(first, "after clear");
    render();
    assert!(log().starts_with(&marker));
    handle_dsp_message(hop(HOP), &ctx);
    line(Some(simplex_visit()), "return");
    line(None, "manual");
    render();
    assert_eq!(log().matches(&marker).count(), 2);
    assert!(log().ends_with("[12:34:56] return\n[12:34:56] manual\n"));
    assert!(!log().contains("Quiet"));
}
