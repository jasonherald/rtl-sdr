//! The voice squelch selector keeps what the user selected. A hop to a
//! channel with a voice squelch of its own shows that one, and the next hop
//! to a channel without one shows the user's again.
use super::*;
use crate::messages::ClusterStatus;

const SYLLABIC: VoiceSquelchMode = VoiceSquelchMode::Syllabic { threshold: 0.15 };
const SNR: VoiceSquelchMode = VoiceSquelchMode::Snr { threshold_db: 6.0 };

fn hop_with(voice: Option<VoiceSquelchMode>) -> DspToUi {
    let mut event = hop(HOP);
    if let DspToUi::ScannerActiveChannelChanged { voice_squelch, .. } = &mut event {
        *voice_squelch = voice;
    }
    event
}

/// What the selector and the threshold row say, once GTK is idle.
#[allow(clippy::cast_possible_truncation)]
fn shown(ctx: &DspEventCtx) -> VoiceSquelchMode {
    let gtk = glib::MainContext::ref_thread_default();
    while gtk.iteration(false) {}
    let radio = &ctx.radio_panel;
    sidebar::RadioPanel::voice_squelch_mode_from_index(
        radio.voice_squelch_row.selected(),
        radio.voice_squelch_threshold_row.value() as f32,
    )
}

/// Select `mode` as the user does, and return the voice squelch commands.
fn select(ctx: &DspEventCtx, rx: &mpsc::Receiver<UiToDsp>, mode: VoiceSquelchMode) -> Vec<UiToDsp> {
    let index = sidebar::RadioPanel::voice_squelch_index_from_mode(mode);
    ctx.radio_panel.voice_squelch_row.set_selected(index);
    assert_eq!(shown(ctx), mode);
    rx.try_iter()
        .filter(|cmd| {
            matches!(
                cmd,
                UiToDsp::SetVoiceSquelchMode(_) | UiToDsp::SetVoiceSquelchThreshold(_)
            )
        })
        .collect()
}

/// The mode or its threshold may follow, and nothing else.
fn assert_sent(commands: &[UiToDsp], mode: VoiceSquelchMode) {
    let threshold = sidebar::RadioPanel::voice_squelch_threshold_from_mode(mode);
    let (first, rest) = commands.split_first().expect("a command");
    assert!(
        matches!(first, UiToDsp::SetVoiceSquelchMode(m) if *m == mode),
        "{commands:?}"
    );
    assert!(
        rest.iter().all(|cmd| match cmd {
            UiToDsp::SetVoiceSquelchMode(m) => *m == mode,
            UiToDsp::SetVoiceSquelchThreshold(t) => t.to_bits() == threshold.to_bits(),
            _ => false,
        }),
        "{commands:?}"
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_selected_voice_squelch_stays_on_a_manual_nfm_channel() {
    let (ctx, rx) = scanning();
    ctx.scanner_panel.master_switch.set_active(false);
    handle_dsp_message(stopped(), &ctx);
    for mode in [SYLLABIC, SNR, SYLLABIC] {
        assert_sent(&select(&ctx, &rx, mode), mode);
        for event in [
            DspToUi::VoiceSquelchOpenChanged(false),
            DspToUi::VoiceSquelchOpenChanged(true),
            DspToUi::DemodModeChanged(DemodMode::Nfm),
        ] {
            handle_dsp_message(event, &ctx);
            assert_eq!(shown(&ctx), mode);
        }
        assert!(rx.try_recv().is_err());
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_selected_voice_squelch_stays_through_hops_without_overrides_and_the_stop() {
    for mode in [SYLLABIC, SNR] {
        let (ctx, rx) = scanning();
        handle_dsp_message(hop_with(None), &ctx);
        assert_sent(&select(&ctx, &rx, mode), mode);
        for _ in 0..3 {
            handle_dsp_message(hop_with(None), &ctx);
            assert_eq!(shown(&ctx), mode);
        }
        ctx.scanner_panel.master_switch.set_active(false);
        let tune = ScannerTune {
            voice_squelch: mode,
            ..snapshot()
        };
        handle_dsp_message(DspToUi::ScannerStopped(tune), &ctx);
        assert_eq!(shown(&ctx), mode);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_selected_syllabic_squelch_is_shown_again_after_a_channel_that_overrides_it() {
    shown_again_after_an_override(SYLLABIC);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_selected_snr_squelch_is_shown_again_after_a_channel_that_overrides_it() {
    shown_again_after_an_override(SNR);
}

fn shown_again_after_an_override(mode: VoiceSquelchMode) {
    let (ctx, rx) = scanning();
    handle_dsp_message(hop_with(None), &ctx);
    assert_sent(&select(&ctx, &rx, mode), mode);
    handle_dsp_message(hop_with(Some(VoiceSquelchMode::Off)), &ctx);
    handle_dsp_message(hop_with(None), &ctx);
    assert_eq!(shown(&ctx), mode, "the scanner left the override");
    assert!(rx.try_recv().is_err(), "a hop only mirrors the gates");
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_voice_squelch_selected_in_a_cluster_scan_stays() {
    for mode in [SYLLABIC, SNR] {
        let (ctx, rx) = scanning();
        let window = || {
            DspToUi::ClusterScanner(ClusterStatus::Window {
                index: 0,
                total: 1,
                center_hz: HOP.into(),
                dwell_only: false,
            })
        };
        handle_dsp_message(window(), &ctx);
        assert_sent(&select(&ctx, &rx, mode), mode);
        // The engine restarts the scan with the new setting.
        for event in [
            DspToUi::ClusterScanner(ClusterStatus::Owner(None)),
            window(),
            DspToUi::VoiceSquelchOpenChanged(false),
        ] {
            handle_dsp_message(event, &ctx);
            assert_eq!(shown(&ctx), mode);
        }
        ctx.scanner_panel.master_switch.set_active(false);
        handle_dsp_message(stopped(), &ctx);
        assert_eq!(shown(&ctx), mode);
    }
}

/// The user has selected `mode`, and the scanner sits on a channel with
/// `channel` as its own.
fn on_an_override(
    mode: VoiceSquelchMode,
    channel: VoiceSquelchMode,
) -> (DspEventCtx, mpsc::Receiver<UiToDsp>) {
    let (ctx, rx) = scanning();
    handle_dsp_message(hop_with(None), &ctx);
    if mode != VoiceSquelchMode::Off {
        assert_sent(&select(&ctx, &rx, mode), mode);
    }
    handle_dsp_message(hop_with(Some(channel)), &ctx);
    assert_eq!(shown(&ctx), channel, "Save Bookmark reads the selector");
    assert!(rx.try_recv().is_err(), "a hop only mirrors the gates");
    (ctx, rx)
}

/// The engine's answer to the end of a scan: the user's setting.
fn stopped_with(mode: VoiceSquelchMode) -> DspToUi {
    DspToUi::ScannerStopped(ScannerTune {
        voice_squelch: mode,
        ..snapshot()
    })
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn the_selector_shows_the_users_setting_after_every_end_of_a_scan() {
    let ends: [(&str, Option<DspToUi>); 4] = [
        ("switched off", None),
        ("no channel left", Some(DspToUi::ScannerEmptyRotation)),
        (
            "recording",
            Some(DspToUi::ScannerMutexStopped(
                crate::messages::ScannerMutexReason::ScannerStoppedForRecording,
            )),
        ),
        ("lost tune", Some(DspToUi::ScannerTuneLost(None))),
    ];
    for (name, event) in ends {
        let (ctx, _rx) = on_an_override(SYLLABIC, VoiceSquelchMode::Off);
        match event {
            Some(event) => handle_dsp_message(event, &ctx),
            None => ctx.scanner_panel.master_switch.set_active(false),
        }
        assert!(!ctx.scanner_panel.master_switch.is_active(), "{name}");
        handle_dsp_message(stopped_with(SYLLABIC), &ctx);
        assert_eq!(shown(&ctx), SYLLABIC, "{name}");
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn the_selector_shows_the_users_setting_when_the_scan_goes_idle() {
    let (ctx, _rx) = on_an_override(SNR, SYLLABIC);
    handle_dsp_message(
        DspToUi::ScannerActiveChannelChanged {
            key: None,
            freq_hz: 0,
            demod_mode: DemodMode::Nfm,
            bandwidth: 0.0,
            name: String::new(),
            ctcss: None,
            voice_squelch: None,
        },
        &ctx,
    );
    assert_eq!(shown(&ctx), SNR);
}

/// The scanner stays on its channel, where the engine keeps the channel's
/// setting in force for the next Play.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_source_stop_leaves_the_channels_setting_on_the_selector() {
    let (ctx, _rx) = on_an_override(SNR, SYLLABIC);
    handle_dsp_message(DspToUi::SourceStopped(None), &ctx);
    assert!(ctx.scanner_panel.master_switch.is_active());
    assert_eq!(shown(&ctx), SYLLABIC);
    handle_dsp_message(hop_with(None), &ctx);
    assert_eq!(shown(&ctx), SNR);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn the_selector_shows_the_users_setting_after_a_satellite_pass_took_the_receiver() {
    let (ctx, _rx) = on_an_override(SYLLABIC, VoiceSquelchMode::Off);
    crate::window::build_tune_to_satellite(&ctx.tune_ctx)(437_550_000, DemodMode::Nfm, 18_000);
    assert!(!ctx.scanner_panel.master_switch.is_active());
    handle_dsp_message(hop_with(Some(SNR)), &ctx);
    handle_dsp_message(stopped_with(SYLLABIC), &ctx);
    assert_eq!(shown(&ctx), SYLLABIC);
}

fn in_mode(mut hop: DspToUi, mode: DemodMode) -> DspToUi {
    if let DspToUi::ScannerActiveChannelChanged { demod_mode, .. } = &mut hop {
        *demod_mode = mode;
    }
    hop
}

/// Whether the selector and its threshold row are there.
fn rows(ctx: &DspEventCtx) -> [bool; 2] {
    let radio = &ctx.radio_panel;
    [
        radio.voice_squelch_row.get_visible(),
        radio.voice_squelch_threshold_row.get_visible(),
    ]
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn no_voice_squelch_row_shows_outside_nfm() {
    let off = Some(VoiceSquelchMode::Off);
    let (ctx, _rx) = on_an_override(SYLLABIC, VoiceSquelchMode::Off);
    assert_eq!(rows(&ctx), [true, false]);
    for own in [None, Some(SNR)] {
        handle_dsp_message(in_mode(hop_with(own), DemodMode::Am), &ctx);
        assert_eq!(rows(&ctx), [false, false], "a hop to AM with {own:?}");
        handle_dsp_message(hop_with(None), &ctx);
        assert_eq!(rows(&ctx), [true, true]);
        handle_dsp_message(hop_with(off), &ctx);
        assert_eq!(rows(&ctx), [true, false]);
    }

    handle_dsp_message(in_mode(hop_with(off), DemodMode::Am), &ctx);
    ctx.scanner_panel.master_switch.set_active(false);
    handle_dsp_message(stopped_with(SYLLABIC), &ctx);
    assert_eq!(shown(&ctx), SYLLABIC);
    assert_eq!(rows(&ctx), [false, false], "a stop in AM");
    ctx.radio_panel.apply_demod_visibility(DemodMode::Nfm);
    assert_eq!(rows(&ctx), [true, true]);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_recalled_voice_squelch_shows_no_row_outside_nfm() {
    let (ctx, _rx) = scanning();
    ctx.radio_panel.apply_demod_visibility(DemodMode::Am);
    recall(&ctx, SNR);
    assert_eq!(shown(&ctx), SNR);
    assert_eq!(rows(&ctx), [false, false]);
}

fn recall(ctx: &DspEventCtx, mode: VoiceSquelchMode) {
    let mut bookmark =
        sidebar::navigation_panel::Bookmark::new("Net", HOP.into(), DemodMode::Nfm, 12_500.0);
    bookmark.voice_squelch_mode = Some(mode);
    crate::window::navigation::restore_bookmark_profile(
        &bookmark,
        &ctx.state,
        &ctx.radio_panel,
        &ctx.gain_row,
        &ctx.agc_row,
        &ctx.volume_button,
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn an_edit_on_an_overriding_channel_is_the_users_setting_from_then_on() {
    let edited = VoiceSquelchMode::Snr { threshold_db: 9.0 };
    for threshold in [false, true] {
        let (ctx, rx) = on_an_override(SYLLABIC, SNR);
        let expected = if threshold {
            ctx.radio_panel.voice_squelch_threshold_row.set_value(9.0);
            // A hop can be on its way, so the command names the mode.
            assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVoiceSquelchMode(m)) if m == edited));
            edited
        } else {
            select(&ctx, &rx, VoiceSquelchMode::Off);
            VoiceSquelchMode::Off
        };
        handle_dsp_message(hop_with(None), &ctx);
        assert_eq!(shown(&ctx), expected);
        handle_dsp_message(hop_with(Some(SNR)), &ctx);
        assert_eq!(shown(&ctx), SNR, "a later visit");
        handle_dsp_message(hop_with(None), &ctx);
        assert_eq!(shown(&ctx), expected);
    }
}

/// The hop was in the queue when the user made the edit.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_hop_event_that_arrives_after_an_edit_does_not_change_the_users_setting() {
    let (ctx, rx) = on_an_override(SNR, VoiceSquelchMode::Off);
    assert_sent(&select(&ctx, &rx, SYLLABIC), SYLLABIC);
    handle_dsp_message(hop_with(Some(SNR)), &ctx);
    handle_dsp_message(hop_with(None), &ctx);
    assert_eq!(shown(&ctx), SYLLABIC);

    // After a stop the fence drops the hop, and the edit is newer than the
    // setting in the reply.
    handle_dsp_message(hop_with(Some(VoiceSquelchMode::Off)), &ctx);
    ctx.scanner_panel.master_switch.set_active(false);
    assert_sent(&select(&ctx, &rx, SNR), SNR);
    handle_dsp_message(hop_with(Some(VoiceSquelchMode::Off)), &ctx);
    handle_dsp_message(stopped_with(SYLLABIC), &ctx);
    assert_eq!(shown(&ctx), SNR);
    assert!(rx.try_recv().is_err(), "mirrors must not issue commands");
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_recalled_voice_squelch_is_the_users_setting_even_if_the_selector_showed_it() {
    // The selector shows the recalled mode already. Whether its rows report
    // a change then is up to GTK; `window/navigation/tests.rs` has the case
    // where none does.
    for (mode, recalled) in [(SNR, SYLLABIC), (SYLLABIC, SNR)] {
        let (ctx, _rx) = on_an_override(mode, recalled);
        recall(&ctx, recalled);
        handle_dsp_message(hop_with(Some(SNR)), &ctx);
        handle_dsp_message(hop_with(None), &ctx);
        assert_eq!(shown(&ctx), recalled);
    }
}

/// Off is not a setting of a bookmark's own, so recalling such a bookmark
/// leaves the voice squelch as the user has it.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn recalling_a_bookmark_stored_with_the_voice_squelch_off_leaves_the_users_setting() {
    let (ctx, rx) = scanning();
    assert_sent(&select(&ctx, &rx, SNR), SNR);
    recall(&ctx, VoiceSquelchMode::Off);
    assert_eq!(shown(&ctx), SNR);
    let touched_voice = rx.try_iter().any(|command| {
        matches!(
            command,
            UiToDsp::SetVoiceSquelchMode(_) | UiToDsp::SetVoiceSquelchThreshold(_)
        )
    });
    assert!(
        !touched_voice,
        "the recall says nothing about the voice squelch"
    );
}

/// The scanner sits on a channel with its own setting when a bookmark
/// stored with Off is recalled: the selector goes on showing the channel's,
/// and the end of the scan shows the user's.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn recalling_a_bookmark_stored_off_on_an_overriding_channel_keeps_the_users_setting() {
    let (ctx, rx) = on_an_override(SYLLABIC, SNR);
    recall(&ctx, VoiceSquelchMode::Off);
    assert_eq!(shown(&ctx), SNR);
    let touched_voice = rx.try_iter().any(|command| {
        matches!(
            command,
            UiToDsp::SetVoiceSquelchMode(_) | UiToDsp::SetVoiceSquelchThreshold(_)
        )
    });
    assert!(
        !touched_voice,
        "the recall says nothing about the voice squelch"
    );
    ctx.scanner_panel.master_switch.set_active(false);
    handle_dsp_message(stopped_with(SYLLABIC), &ctx);
    assert_eq!(shown(&ctx), SYLLABIC);
}
