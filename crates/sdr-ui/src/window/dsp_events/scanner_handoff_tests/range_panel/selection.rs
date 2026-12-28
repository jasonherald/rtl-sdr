//! Exercise the installed controllers and the real range form with synthetic FFTs.
use super::*;
use gtk4::gdk;
use sdr_core::{SharedFftBuffer, fft_buffer::FftGeometry};

fn capture(rig: &Rig, local: bool) {
    let ctx = &rig.ctx;
    let view = &ctx.spectrum_handle;
    let geometry = FftGeometry {
        source_id: ctx.state.source_id.get(),
        center_hz: 150_093_750.0,
        span_hz: f64::from(SAMPLE_RATE_HZ),
        local_tuner: local,
        ..FftGeometry::default()
    };
    ctx.state.center_frequency.set(geometry.center_hz);
    view.set_center_frequency(geometry.center_hz);
    view.set_display_bandwidth(geometry.span_hz);
    view.poll_receiver_frame(
        &SharedFftBuffer::test_frame(&[-35.0; 1024], geometry),
        geometry.source_id,
    );
    tick(rig.panel());
}

fn controller<T: IsA<glib::Object>>(area: &impl IsA<gtk4::Widget>) -> T {
    area.observe_controllers()
        .iter::<glib::Object>()
        .find_map(|c| c.ok()?.downcast::<T>().ok())
        .expect("controller installed")
}

fn drag(rig: &Rig, pane: usize, from: f64, to: f64) {
    let tool = &rig.ctx.spectrum_handle.selection;
    let area = tool.pane(pane);
    area.allocate(800, 240, -1, None);
    let drag = controller::<gtk4::GestureDrag>(&area);
    tool.select.set_active(true);
    assert!(tool.select.is_active());
    if pane == 1 {
        controller::<gtk4::GestureClick>(&area)
            .emit_by_name::<()>("pressed", &[&1_i32, &from, &100.0]);
    }
    drag.emit_by_name::<()>("drag-begin", &[&from, &100.0]);
    drag.emit_by_name::<()>("drag-update", &[&(to - from), &0.0]);
    drag.emit_by_name::<()>("drag-end", &[&(to - from), &0.0]);
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn spectrum_and_reverse_waterfall_drag_match_typed_start() {
    let typed = Rig::new(&json!({}));
    typed.ready("150.025");
    let expected = typed.start();
    for (pane, start, end) in [(0, 100.0, 180.0), (1, 180.0, 100.0)] {
        let rig = Rig::new(&json!({}));
        let panel = rig.panel();
        panel.mode_row.set_selected(0);
        capture(&rig, true);
        drag(&rig, pane, start, end);
        rig.ctx.spectrum_handle.selection.search.emit_clicked();
        assert_eq!(panel.mode_row.selected(), MODE_RANGE);
        assert_eq!(panel.range.lower.text(), "150.000000");
        assert_eq!(panel.range.upper.text(), "150.025000");
        rig.until(|| panel.master_switch.is_sensitive());
        assert!(rig.ctx.state.range_search.selection().is_none());
        let text = panel.range.preview.subtitle().unwrap();
        assert!(
            text.contains("12.500 kHz step")
                && text.contains("3 centers")
                && text.contains("0 locked")
        );
        let req = rig.start();
        assert_eq!(req.grid, expected.grid);
        assert_eq!(req.locked, expected.locked);
        assert_eq!(
            rig.ctx.state.range_search.selection().unwrap().grid,
            req.grid
        );
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn edit_then_cancel_preserves_form_and_saved_exclusions() {
    let rig = super::controls::restored();
    let saved = rig.ctx.state.range_search.selection();
    let rows = &rig.panel().range;
    capture(&rig, true);
    drag(&rig, 1, 100.0, 180.0);
    rig.ctx.spectrum_handle.selection.search.emit_clicked();
    rig.until(|| rig.panel().master_switch.is_sensitive());
    assert!(rows.preview.subtitle().unwrap().contains("1 locked"));
    assert!(!rows.clear.is_sensitive());
    rows.upper.set_text("150.04");
    rows.spacing.set_text("10");
    assert!(rows.preview.has_css_class("error"));
    assert!(!rig.panel().master_switch.is_sensitive());
    rows.bandwidth.set_text("10");
    rig.until(|| rig.panel().master_switch.is_sensitive());
    assert!(rows.preview.subtitle().unwrap().contains("5 centers"));
    assert_eq!(rig.ctx.state.range_search.selection(), saved);
    rows.cancel.emit_clicked();
    assert_eq!(rows.upper.text(), "150.025000");
    assert_eq!(rows.spacing.text(), "12.500");
    assert_eq!(rows.bandwidth.text(), "12.500");
    assert!(!rows.cancel.is_visible());
    assert_eq!(rig.ctx.state.range_search.selection(), saved);
}

fn press(rig: &Rig, key: gdk::Key, modifiers: gdk::ModifierType) {
    let button = &rig.ctx.spectrum_handle.selection.select;
    let keys = controller::<gtk4::EventControllerKey>(button);
    assert!(keys.emit_by_name::<bool>("key-pressed", &[&key, &0_u32, &modifiers]));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn keyboard_selection_and_zero_width_never_tune() {
    let rig = Rig::new(&json!({}));
    capture(&rig, true);
    let tool = &rig.ctx.spectrum_handle.selection;
    drag(&rig, 0, 125.0, 125.0);
    assert!(!tool.search.is_sensitive());
    tool.search.emit_clicked();
    assert!(!rig.panel().range.cancel.is_visible());
    tool.select.set_active(true);
    press(&rig, gdk::Key::Right, gdk::ModifierType::empty());
    press(&rig, gdk::Key::Left, gdk::ModifierType::SHIFT_MASK);
    tool.search.emit_clicked();
    assert_eq!(rig.panel().range.lower.text(), "149.971250");
    assert_eq!(rig.panel().range.upper.text(), "150.216250");
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn stale_frames_and_receiver_locks_cannot_open_a_draft() {
    let rig = Rig::new(&json!({}));
    let view = &rig.ctx.spectrum_handle;
    let tool = &view.selection;
    capture(&rig, false);
    assert!(!tool.select.is_sensitive());
    for change in 0..7 {
        capture(&rig, true);
        drag(&rig, 1, 10.0, 300.0);
        match change {
            0 => view.set_center_frequency(150_200_000.0),
            1 => view.set_display_bandwidth(2_500_000.0),
            2 => view.clear_displays(),
            3 => rig
                .ctx
                .state
                .source_id
                .set(crate::messages::SourceSelectionId(7)),
            4 => rig.ctx.state.converter_edits_pending.set(1),
            5 => rig.ctx.state.acars_pending.set(true),
            _ => view.enter_scanner_mode(149_000_000.0, 151_000_000.0),
        }
        tool.search.emit_clicked();
        assert!(!rig.panel().range.cancel.is_visible());
        assert!(rig.rx.try_recv().is_err());
        rig.ctx.state.acars_pending.set(false);
        rig.ctx.state.converter_edits_pending.set(0);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn resize_zoom_and_scanner_takeover_retire_the_gesture() {
    let rig = Rig::new(&json!({}));
    capture(&rig, true);
    let view = &rig.ctx.spectrum_handle;
    let tool = &view.selection;
    let area = tool.pane(1);
    let gesture = controller::<gtk4::GestureDrag>(&area);
    for change in 0..3 {
        tick(rig.panel());
        area.allocate(800, 240, -1, None);
        tool.select.set_active(true);
        assert!(tool.select.is_active());
        gesture.emit_by_name::<()>("drag-begin", &[&400.0, &100.0]);
        match change {
            0 => area.allocate(600, 240, -1, None),
            1 => {
                let scroll = controller::<gtk4::EventControllerScroll>(&area);
                assert!(scroll.emit_by_name::<bool>("scroll", &[&0.0, &-1.0]));
            }
            _ => view.enter_scanner_mode(149_000_000.0, 151_000_000.0),
        }
        gesture.emit_by_name::<()>("drag-update", &[&200.0, &0.0]);
        gesture.emit_by_name::<()>("drag-end", &[&200.0, &0.0]);
        assert!(!tool.select.is_active());
        assert!(rig.rx.try_recv().is_err());
        assert!(view.vfo_offset_hz().abs() < f64::EPSILON);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn preview_leaves_recording_and_previous_scanner_mode_intact() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    panel.mode_row.set_selected(1);
    rig.ctx.state.audio_recording_active.set(true);
    capture(&rig, true);
    drag(&rig, 0, -80.0, 900.0);
    rig.ctx.spectrum_handle.selection.search.emit_clicked();
    assert_eq!(panel.range.lower.text(), "149.968750");
    assert_eq!(panel.range.upper.text(), "150.218750");
    rig.until(|| panel.master_switch.is_sensitive());
    panel.range.cancel.emit_clicked();
    assert_eq!(panel.mode_row.selected(), 1);
    assert!(rig.ctx.state.audio_recording_active.get());
    assert!(rig.ctx.state.range_search.selection().is_none());
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn inactive_tool_leaves_fft_passive_and_waterfall_click_tuning_enabled() {
    let rig = Rig::new(&json!({}));
    capture(&rig, true);
    let tool = &rig.ctx.spectrum_handle.selection;
    let fft = tool.pane(0);
    fft.allocate(800, 240, -1, None);
    let gesture = controller::<gtk4::GestureDrag>(&fft);
    gesture.emit_by_name::<()>("drag-begin", &[&400.0, &100.0]);
    gesture.emit_by_name::<()>("drag-update", &[&200.0, &0.0]);
    gesture.emit_by_name::<()>("drag-end", &[&200.0, &0.0]);
    assert!(rig.rx.try_recv().is_err());
    let waterfall = tool.pane(1);
    waterfall.allocate(800, 240, -1, None);
    controller::<gtk4::GestureClick>(&waterfall)
        .emit_by_name::<()>("pressed", &[&1_i32, &600.0, &100.0]);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetVfoOffset(62_500.0))
    ));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn window_escape_cancels_only_an_active_mark_with_focus_elsewhere() {
    let rig = Rig::new(&json!({}));
    capture(&rig, true);
    let tool = &rig.ctx.spectrum_handle.selection;
    let window = gtk4::Window::new();
    let field = gtk4::Entry::new();
    window.set_child(Some(&field));
    let keys = tool.escape_controller();
    window.add_controller(keys.clone());
    assert_eq!(keys.propagation_phase(), gtk4::PropagationPhase::Capture);
    let press = |key: gdk::Key| {
        keys.emit_by_name::<bool>("key-pressed", &[&key, &0_u32, &gdk::ModifierType::empty()])
    };
    tool.select.set_active(true);
    assert!(field.grab_focus());
    assert!(tool.search.is_visible());
    assert!(!press(gdk::Key::Left));
    assert!(press(gdk::Key::Escape));
    assert!(!tool.select.is_active());
    assert!(!tool.search.is_visible());
    assert!(!press(gdk::Key::Escape));
    assert!(rig.rx.try_recv().is_err());
    window.close();
}
