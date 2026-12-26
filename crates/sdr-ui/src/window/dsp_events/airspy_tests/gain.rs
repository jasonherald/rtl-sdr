use super::*;
use crate::messages::{AgcType, AirspyGain, GainEdit, GainEditId, GainOutcome};
use sidebar::source_panel as panel;

fn setup(mode: Option<AgcType>) -> (DspEventCtx, sidebar::SidebarPanels, mpsc::Receiver<UiToDsp>) {
    adw::init().unwrap();
    let (tune, rx) = receiver();
    let panels = sidebar::build_panels();
    let config = &tune.state.config;
    save_source_device_index(config, DEVICE_AIRSPY);
    if let Some(mode) = mode {
        panel::save_agc_type(config, mode);
        panel::save_source_rtl_gain_db(config, 14.9);
    }
    crate::window::connect_source_panel(
        &panels,
        &tune.state,
        &adw::ToastOverlay::new(),
        Rc::default(),
        config,
        &Rc::default(),
    );
    let ctx = rate_dispatcher(tune, &panels);
    let initial = rx
        .try_iter()
        .filter_map(|msg| match msg {
            UiToDsp::RestoreTunerGains {
                rtl_db,
                rtl_agc,
                airspy,
            } => Some((rtl_db, rtl_agc, airspy)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let db = if mode.is_some() { 14.9 } else { 0.0 };
    let agc = mode.unwrap_or(AgcType::Software);
    assert_eq!(initial, [(db, agc, AirspyGain { step: 14, agc })]);
    assert_eq!(ctx.gain_row.value(), 14.0);
    assert_eq!(ctx.agc_row.selected(), panel::selected_from_agc_type(agc));
    (ctx, panels, rx)
}

fn reply(ctx: &DspEventCtx, id: u64, step: u8, agc: AgcType, outcome: GainOutcome) {
    handle_dsp_message(
        DspToUi::AirspyGainResult {
            id: GainEditId(id),
            gain: AirspyGain { step, agc },
            outcome,
        },
        ctx,
    );
}

fn no_gain_writes(rx: &mpsc::Receiver<UiToDsp>) {
    assert!(!rx.try_iter().any(|msg| matches!(
        msg,
        UiToDsp::SetAirspyGain { .. }
            | UiToDsp::SetGain(_)
            | UiToDsp::SetAgc(_)
            | UiToDsp::SetSoftwareAgc(_)
    )));
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_gain_rollback_restores_the_agc_and_squelch_controls_without_echo() {
    let (ctx, panels, rx) = setup(None);
    let squelch = &panels.radio.squelch_enabled_row;
    assert!(!squelch.is_sensitive());
    ctx.agc_row.set_selected(panel::AGC_TYPE_OFF_IDX);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyGain {
            id: GainEditId(1),
            edit: GainEdit::Agc(AgcType::Off)
        })
    ));
    assert!(squelch.is_sensitive());
    assert_eq!(panel::load_airspy_gain(&ctx.config), AirspyGain::default());
    reply(&ctx, 1, 14, AgcType::Software, GainOutcome::Rejected);
    assert_eq!(ctx.agc_row.selected(), panel::AGC_TYPE_SOFTWARE_IDX);
    assert!(!ctx.gain_row.is_sensitive());
    assert!(!squelch.is_sensitive());
    assert!(!panels.radio.squelch_level_row.is_sensitive());
    assert!(!panels.radio.auto_squelch_row.is_sensitive());
    no_gain_writes(&rx);

    ctx.agc_row.set_selected(panel::AGC_TYPE_HARDWARE_IDX);
    let _ = rx.try_iter().count();
    reply(&ctx, 2, 14, AgcType::Software, GainOutcome::ReopenRequired);
    assert!(ctx.agc_row.subtitle().unwrap().contains("Press Play"));
    panels.source.device_row.set_selected(DEVICE_RTLSDR);
    assert_eq!(ctx.agc_row.subtitle().unwrap(), "Automatic gain control");
    panels.source.device_row.set_selected(DEVICE_AIRSPY);
    assert!(ctx.agc_row.subtitle().unwrap().contains("Press Play"));
    assert_eq!(panel::load_airspy_gain(&ctx.config), AirspyGain::default());
    handle_dsp_message(
        DspToUi::GainList {
            source_id: ctx.state.source_id.get(),
            gains: vec![0.0, 21.0],
        },
        &ctx,
    );
    assert_eq!(ctx.agc_row.subtitle().unwrap(), "Automatic gain control");
    no_gain_writes(&rx);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_gain_round_trips_both_endpoints_and_ignores_late_tables() {
    let (ctx, panels, rx) = setup(Some(AgcType::Off));
    let device = &panels.source.device_row;
    for (id, step) in [(1, 0), (2, 21)] {
        ctx.gain_row.set_value(f64::from(step));
        assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetAirspyGain {
            id: GainEditId(i), edit: GainEdit::Step(s)
        }) if i == id && s == step));
        let source_id = ctx.state.source_id.get();
        device.set_selected(DEVICE_RTLSDR);
        reply(&ctx, id, step, AgcType::Off, GainOutcome::Accepted);
        handle_dsp_message(
            DspToUi::GainList {
                source_id,
                gains: vec![0.0, 21.0],
            },
            &ctx,
        );
        assert_eq!(ctx.gain_row.value(), 14.9);
        assert_eq!(ctx.gain_row.digits(), 1);
        assert!(ctx.gain_row.adjustment().upper() > 21.0);
        assert_eq!(panel::load_source_rtl_gain_db(&ctx.config), 14.9);
        assert_eq!(panel::load_airspy_gain(&ctx.config).step, step);
        device.set_selected(DEVICE_AIRSPY);
        assert_eq!(ctx.gain_row.value(), f64::from(step));
        assert_eq!(ctx.gain_row.digits(), 0);
        assert_eq!(ctx.gain_row.subtitle().unwrap(), "Linearity step");
        no_gain_writes(&rx);
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn airspy_gain_rapid_edits_reconcile_to_the_latest_reply_and_keep_rtl_agc() {
    let (ctx, panels, rx) = setup(Some(AgcType::Off));
    ctx.gain_row.set_value(14.9);
    assert_eq!(ctx.gain_row.value(), 15.0);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyGain {
            id: GainEditId(1),
            edit: GainEdit::Step(15)
        })
    ));
    ctx.agc_row.set_selected(panel::AGC_TYPE_HARDWARE_IDX);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyGain {
            id: GainEditId(2),
            edit: GainEdit::Agc(AgcType::Hardware)
        })
    ));
    reply(&ctx, 1, 14, AgcType::Off, GainOutcome::Rejected);
    assert_eq!(ctx.agc_row.selected(), panel::AGC_TYPE_HARDWARE_IDX);
    assert!(ctx.agc_row.subtitle().unwrap().contains("Applying"));
    reply(&ctx, 2, 14, AgcType::Hardware, GainOutcome::Accepted);
    assert_eq!(ctx.gain_row.value(), 14.0);
    reply(&ctx, 1, 15, AgcType::Off, GainOutcome::Accepted);
    assert_eq!(
        panel::load_airspy_gain(&ctx.config),
        AirspyGain {
            step: 14,
            agc: AgcType::Hardware
        }
    );
    panels.source.device_row.set_selected(DEVICE_RTLSDR);
    assert_eq!(ctx.agc_row.selected(), panel::AGC_TYPE_OFF_IDX);
    assert!(ctx.gain_row.is_sensitive());
    panels.source.device_row.set_selected(DEVICE_AIRSPY);
    assert_eq!(ctx.agc_row.selected(), panel::AGC_TYPE_HARDWARE_IDX);
    assert!(!ctx.gain_row.is_sensitive());
    no_gain_writes(&rx);
}
