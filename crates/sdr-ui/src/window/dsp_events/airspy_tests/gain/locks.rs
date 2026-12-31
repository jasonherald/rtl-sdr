//! Which AGC type locks the gain row and the squelch rows.

use super::*;

/// The caption a locked row shows in place of its unit.
const REASON: &str = "Disabled while hardware AGC is on";

/// `unit` is the gain row's caption while it can be edited.
fn assert_rows(ctx: &DspEventCtx, panels: &sidebar::SidebarPanels, locked: bool, unit: &str) {
    let radio = &panels.radio;
    let squelch = &radio.squelch_enabled_row;
    assert_eq!(ctx.gain_row.is_sensitive(), !locked);
    assert_eq!(squelch.is_sensitive(), !locked);
    assert_eq!(radio.squelch_level_row.is_sensitive(), !locked);
    assert_eq!(radio.auto_squelch_row.is_sensitive(), !locked);
    let (gain_caption, squelch_caption) = if locked { (REASON, REASON) } else { (unit, "") };
    assert_eq!(ctx.gain_row.subtitle().unwrap_or_default(), gain_caption);
    assert_eq!(squelch.subtitle().unwrap_or_default(), squelch_caption);
}

fn rtl_gain_writes(rx: &mpsc::Receiver<UiToDsp>) -> Vec<f64> {
    rx.try_iter()
        .filter_map(|msg| match msg {
            UiToDsp::SetGain(db) => Some(db),
            _ => None,
        })
        .collect()
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn only_a_saved_hardware_agc_starts_with_the_gain_and_squelch_rows_locked() {
    for (saved, locked) in [
        (None, false),
        (Some(AgcType::Off), false),
        (Some(AgcType::Software), false),
        (Some(AgcType::Hardware), true),
    ] {
        let (ctx, panels, _rx) = setup(saved);
        assert_rows(&ctx, &panels, locked, "Linearity step");
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn choosing_an_agc_type_locks_the_rows_only_for_hardware() {
    let (ctx, panels, _rx) = setup(None);
    for (choice, locked) in [
        (panel::AGC_TYPE_HARDWARE_IDX, true),
        (panel::AGC_TYPE_SOFTWARE_IDX, false),
        (panel::AGC_TYPE_HARDWARE_IDX, true),
        (panel::AGC_TYPE_OFF_IDX, false),
    ] {
        ctx.agc_row.set_selected(choice);
        assert_rows(&ctx, &panels, locked, "Linearity step");
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn an_airspy_step_edit_under_software_agc_is_sent_and_saved_once_accepted() {
    let (ctx, panels, rx) = setup(None);
    assert_rows(&ctx, &panels, false, "Linearity step");
    ctx.gain_row.set_value(9.0);
    assert!(matches!(
        rx.try_recv(),
        Ok(UiToDsp::SetAirspyGain {
            id: GainEditId(1),
            edit: GainEdit::Step(9)
        })
    ));
    assert_eq!(panel::load_airspy_gain(&ctx.config), AirspyGain::default());
    reply(&ctx, 1, 9, AgcType::Software, GainOutcome::Accepted);
    let accepted = AirspyGain {
        step: 9,
        agc: AgcType::Software,
    };
    assert_eq!(panel::load_airspy_gain(&ctx.config), accepted);
    assert_eq!(ctx.gain_row.value(), 9.0);
    assert_rows(&ctx, &panels, false, "Linearity step");
    no_gain_writes(&rx);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn an_rtl_gain_edit_reaches_the_engine_unless_hardware_agc_holds_the_tuner() {
    let (ctx, panels, rx) = setup(Some(AgcType::Software));
    panels.source.device_row.set_selected(DEVICE_RTLSDR);
    assert_rows(&ctx, &panels, false, "dB");
    let _ = rx.try_iter().count();
    for (choice, db, sent) in [
        (panel::AGC_TYPE_SOFTWARE_IDX, 30.0, true),
        (panel::AGC_TYPE_HARDWARE_IDX, 20.0, false),
        (panel::AGC_TYPE_OFF_IDX, 10.0, true),
    ] {
        ctx.agc_row.set_selected(choice);
        // The caption stays that of the RTL-SDR whatever the AGC type.
        assert_rows(&ctx, &panels, !sent, "dB");
        let _ = rx.try_iter().count();
        // A bookmark recall sets the value of a locked row as well.
        ctx.gain_row.set_value(db);
        let expected = if sent { vec![db] } else { Vec::new() };
        assert_eq!(rtl_gain_writes(&rx), expected);
        assert_eq!(panel::load_source_rtl_gain_db(&ctx.config), db);
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn a_source_switch_applies_the_lock_of_the_receiver_it_selects() {
    let (ctx, panels, _rx) = setup(Some(AgcType::Software));
    ctx.agc_row.set_selected(panel::AGC_TYPE_HARDWARE_IDX);
    reply(&ctx, 1, 14, AgcType::Hardware, GainOutcome::Accepted);
    assert_rows(&ctx, &panels, true, "Linearity step");
    let device = &panels.source.device_row;
    device.set_selected(DEVICE_RTLSDR);
    assert_eq!(ctx.agc_row.selected(), panel::AGC_TYPE_SOFTWARE_IDX);
    assert_rows(&ctx, &panels, false, "dB");
    device.set_selected(DEVICE_AIRSPY);
    assert_eq!(ctx.agc_row.selected(), panel::AGC_TYPE_HARDWARE_IDX);
    assert_rows(&ctx, &panels, true, "Linearity step");
}

/// The AGC lock alone greys the squelch rows. A mode without squelch adds a
/// note, which gives way to the reason of the lock and comes back after it.
#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn the_agc_lock_greys_the_squelch_rows_and_the_mode_only_adds_a_note() {
    use sdr_types::DemodMode::{Cw, Nfm};
    const NOTE: &str = "Not used in this mode · setting kept";
    let (ctx, panels, _rx) = setup(Some(AgcType::Off));
    let radio = &panels.radio;
    let assert_squelch = |usable: bool, caption: &str| {
        assert_eq!(radio.squelch_enabled_row.is_sensitive(), usable);
        assert_eq!(radio.squelch_level_row.is_sensitive(), usable);
        assert_eq!(radio.auto_squelch_row.is_sensitive(), usable);
        let shown = radio.squelch_enabled_row.subtitle().unwrap_or_default();
        assert_eq!(shown, caption);
    };
    for (mode, note) in [(Cw, NOTE), (Nfm, ""), (Cw, NOTE)] {
        radio.apply_demod_visibility(mode);
        assert_squelch(true, note);
        ctx.agc_row.set_selected(panel::AGC_TYPE_HARDWARE_IDX);
        assert_squelch(false, REASON);
        // A mode change under the lock does not lift it.
        for under_lock in [Nfm, Cw, mode] {
            radio.apply_demod_visibility(under_lock);
            assert_squelch(false, REASON);
        }
        ctx.agc_row.set_selected(panel::AGC_TYPE_OFF_IDX);
        assert_squelch(true, note);
    }
}
