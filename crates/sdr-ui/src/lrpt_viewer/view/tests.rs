#![allow(clippy::unwrap_used)]
use super::*;

const APID: u16 = 64;
const HEIGHT: usize = 8;

fn push(image: &LrptImage, count: usize, grey: u8) {
    for _ in 0..count {
        image.push_line(APID, &[grey; IMAGE_WIDTH]);
    }
}

/// Compare both the export button's snapshot and the actual Cairo surface.
fn assert_rows(view: &LrptImageView, expected: &[u8]) {
    view.drain_new_lines();
    assert!(matches!(
        view.snapshot_for_export(),
        Some(ExportSnapshot::Channel { apid: APID, .. })
    ));
    let (apid, buffer) = view
        .snapshot_active_channel()
        .expect("an exportable channel");
    assert_eq!(apid, APID);
    assert_eq!(buffer.lines, expected.len());
    for (row, &pixel) in buffer
        .pixels
        .as_chunks::<IMAGE_WIDTH>()
        .0
        .iter()
        .zip(expected)
    {
        assert!(row.iter().all(|&v| v == pixel));
    }
    assert_eq!(view.renderer.borrow().n_lines(APID), expected.len());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rendered.png");
    view.renderer.borrow().export_png(&path).unwrap();
    let mut file = std::fs::File::open(path).unwrap();
    let mut png = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!(usize::try_from(png.height()).unwrap(), expected.len());
    let stride = usize::try_from(png.stride()).unwrap();
    let pixels = png.data().unwrap();
    for (row, &pixel) in pixels.chunks_exact(stride).zip(expected) {
        let value = u32::from_ne_bytes(row[..4].try_into().unwrap());
        assert_eq!(value & 0xff, u32::from(pixel));
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_stop_exports_tail_then_replaces_shorter_same_apid() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    push(&image, HEIGHT, 77);
    assert_rows(&view, &[77; HEIGHT]);
    push(&image, 1, 78);
    let stopped = image.take_for_export().unwrap();
    image.reset_decoder();
    image.retain_manual(&stopped);
    drop(stopped);
    assert_rows(&view, &[77, 77, 77, 77, 77, 77, 77, 77, 78]);
    push(&image, 4, 88);
    assert_rows(&view, &[88; 4]);
    push(&image, 8, 99);
    assert_rows(&view, &[88, 88, 88, 88, 99, 99, 99, 99, 99, 99, 99, 99]);
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_late_stop_cannot_restore_old_pixels_at_same_height() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    push(&image, HEIGHT, 77);
    view.drain_new_lines();
    let old = image.take_for_export().unwrap();
    push(&image, HEIGHT, 88);
    assert_rows(&view, &[88; HEIGHT]);
    image.retain_manual(&old);
    assert_rows(&view, &[88; HEIGHT]);
    image.clear();
    push(&image, HEIGHT, 99);
    assert_rows(&view, &[99; HEIGHT]);
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_restart_invalidates_composite_and_resets_selection() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
    for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
        image.push_line(id, &[77; IMAGE_WIDTH]);
    }
    view.drain_new_lines();
    image.retain_manual(&image.take_for_export().unwrap());
    assert!(
        view.renderer
            .borrow_mut()
            .set_composite(recipe, &view.displayed_image())
    );
    assert!(matches!(
        view.snapshot_for_export(),
        Some(ExportSnapshot::Composite { .. })
    ));
    assert_eq!(view.cached_composite_min_height(), Some(1));
    assert_eq!(view.current_composite_min_height(recipe), Some(1));
    let generation = view.renderer.borrow().composite_gen();
    view.set_paused(true);
    push(&image, 1, 99);
    assert!(view.snapshot_for_export().is_none());
    assert!(view.is_paused());
    view.set_paused(false);
    assert_rows(&view, &[99]);
    assert_eq!(view.known_apids(), vec![APID]);
    assert!(view.active_composite().is_none());
    assert_eq!(view.cached_composite_min_height(), None);
    assert_ne!(generation, view.renderer.borrow().composite_gen());
    image.retain_manual(&image.take_for_export().unwrap());
    view.clear();
    assert!(view.snapshot_for_export().is_none());
    assert!(view.image.for_display().snapshot_channel(APID).is_none());
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_stop_leaves_scheduled_export_to_recorder() {
    libadwaita::init().unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = crate::state::AppState::new_shared(tx, std::sync::Arc::new(config));
    let view = LrptImageView::new(state.lrpt_image.clone());
    push(&state.lrpt_image, HEIGHT, 77);
    let stopped = state.lrpt_image.take_for_export();
    state.lrpt_recording_pass.replace(Some((
        sdr_sat::METEOR_M2_3_NORAD_ID,
        jiff::Timestamp::UNIX_EPOCH,
    )));
    state
        .satellite_handoff
        .replace(crate::state::SatelliteHandoff::Active);
    LrptImageView::on_source_stop(&state, stopped.as_ref());
    assert!(view.image.for_display().snapshot_channel(APID).is_none());
    // A previous PNG worker still owns its recording marker. The
    // receiver has already returned to the manual operator.
    state
        .satellite_handoff
        .replace(crate::state::SatelliteHandoff::Idle);
    LrptImageView::on_source_stop(&state, stopped.as_ref());
    drop(stopped);
    assert!(state.lrpt_image.take_for_export().is_none());
    state.lrpt_image.reset_decoder();
    LrptImageView::on_source_stop(&state, None);
    assert_rows(&view, &[77; HEIGHT]);
    view.shutdown();
    let reopened = LrptImageView::new(state.lrpt_image.clone());
    assert_rows(&reopened, &[77; HEIGHT]);
    reopened.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_first_rows_preserve_pending_composite() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
    assert!(!view.set_composite(recipe));
    push(&image, 1, 99);
    assert!(view.snapshot_for_export().is_none());
    assert_eq!(view.active_composite(), Some(recipe));
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_export_does_not_silently_advance_to_another_pass() {
    libadwaita::init().unwrap();
    for paused in [false, true] {
        let image = LrptImage::new();
        let view = LrptImageView::new(image.clone());
        push(&image, HEIGHT, 77);
        image.retain_manual(&image.take_for_export().unwrap());
        view.drain_new_lines();
        view.set_paused(paused);
        push(&image, HEIGHT, 88);
        assert!(view.snapshot_for_export().is_none());
        if paused {
            assert!(view.snapshot_for_export().is_none());
            view.set_paused(false);
        }
        assert_rows(&view, &[88; HEIGHT]);
        view.shutdown();
    }
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_composite_before_first_tick_is_bound_to_stopped_pass() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
    let ids = [recipe.r_apid, recipe.g_apid, recipe.b_apid];
    for id in ids {
        image.push_line(id, &[77; IMAGE_WIDTH]);
    }
    image.retain_manual(&image.take_for_export().unwrap());
    assert!(view.set_composite(recipe));
    let token = view.renderer.borrow().composite_gen();
    for id in ids {
        image.push_line(id, &[88; IMAGE_WIDTH]);
    }
    // Simulate the dropdown requesting a refresh before the next row poll.
    assert!(!view.set_composite(recipe));
    assert_ne!(view.renderer.borrow().composite_gen(), token);
    assert_eq!(view.active_composite(), None);
    assert_eq!(view.cached_composite_min_height(), None);
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_viewer_clear_revokes_manual_stop_and_preserves_recorder_ownership() {
    const GREY: u8 = 77;
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    push(&image, HEIGHT, GREY);
    let queued = image.take_for_export().unwrap();
    view.clear();
    image.retain_manual(&queued);
    assert!(view.snapshot_for_export().is_none());
    image.with_export_assembler(|a| assert!(a.channel(APID).is_some()));

    image.begin_scheduled_pass();
    view.clear();
    push(&image, HEIGHT, GREY);
    let scheduled = image.take_for_export().unwrap();
    image.retain_manual(&scheduled);
    assert!(view.snapshot_for_export().is_none());
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_stopped_composite_can_retry_without_invalidating_a_newer_build() {
    const GREY: u8 = 77;
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
    for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
        image.push_line(id, &[GREY; IMAGE_WIDTH]);
    }
    assert!(view.set_composite(recipe));
    let token = view.renderer.borrow().composite_gen();
    let queued = image.take_for_export().unwrap();
    retry_composite_build(&view.renderer, recipe, token);
    image.retain_manual(&queued);
    assert_eq!(view.cached_composite_min_height(), None);
    assert_eq!(view.current_composite_min_height(recipe), Some(1));
    assert!(view.set_composite(recipe));
    retry_composite_build(&view.renderer, recipe, token);
    assert_eq!(view.cached_composite_min_height(), Some(1));
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_correction_before_same_height_restart_replaces_every_row() {
    const ORIGINAL: u8 = 23;
    const CORRECTED: u8 = 91;
    const NEXT: u8 = 142;
    const GROUP: usize = sdr_lrpt::image::MCU_SIDE;
    const ROWS: usize = GROUP * 2;
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    push(&image, ROWS, ORIGINAL);
    view.drain_new_lines();
    image.correct_last_group(APID, &vec![CORRECTED; GROUP * IMAGE_WIDTH]);
    let stopped = image.take_for_export().unwrap();
    push(&image, ROWS, NEXT);
    // The export click itself is the first poll since the correction.
    assert!(view.snapshot_for_export().is_none());
    image.retain_manual(&stopped);
    assert_rows(&view, &[NEXT; ROWS]);
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_stop_during_composite_refresh_preserves_preview() {
    const ORIGINAL: u8 = 23;
    const CORRECTED: u8 = 91;
    const GROUP: usize = sdr_lrpt::image::MCU_SIDE;
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
    for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
        for _ in 0..GROUP {
            image.push_line(id, &[ORIGINAL; IMAGE_WIDTH]);
        }
    }
    view.drain_new_lines();
    assert!(view.renderer.borrow_mut().set_composite(recipe, &image));
    view.set_paused(true);
    image.correct_last_group(recipe.r_apid, &vec![CORRECTED; GROUP * IMAGE_WIDTH]);
    view.drain_new_lines();
    view.set_paused(false);
    // The refresh timer checked the height just before the DSP detached the image.
    assert_eq!(view.current_composite_min_height(recipe), Some(GROUP));
    let stopped = image.take_for_export().unwrap();
    image.reset_decoder();
    assert!(!view.set_composite(recipe));
    assert!(view.renderer.borrow().has_composite_cache());
    assert!(view.snapshot_for_export().is_none());
    image.retain_manual(&stopped);
    assert!(matches!(
        view.snapshot_for_export(),
        Some(ExportSnapshot::Composite { snapshot, .. })
            if snapshot.height == GROUP
                && snapshot.r_pixels.iter().all(|&pixel| pixel == CORRECTED)
    ));
    view.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_manual_image_survives_only_empty_scheduled_passes() {
    const MANUAL: u8 = 71;
    const SCHEDULED: u8 = 142;
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    push(&image, HEIGHT, MANUAL);
    image.retain_manual(&image.take_for_export().unwrap());
    let view = LrptImageView::new(image.clone());
    assert_rows(&view, &[MANUAL; HEIGHT]);

    // GTK can poll again while the ordered DSP reset is still queued.
    view.reset_after_handoff();
    view.drain_new_lines();
    image.begin_scheduled_pass();
    view.drain_new_lines();
    assert_eq!(view.known_apids(), [] as [u16; 0]);
    assert!(view.snapshot_for_export().is_none());
    assert!(image.take_for_export().is_none());
    view.shutdown();

    let reopened = LrptImageView::new(image.clone());
    assert_rows(&reopened, &[MANUAL; HEIGHT]);
    image.begin_scheduled_pass();
    push(&image, HEIGHT, SCHEDULED);
    // Even if GTK is late, the DSP's first rows must survive the reset.
    reopened.reset_after_handoff();
    assert_rows(&reopened, &[SCHEDULED; HEIGHT]);
    let recorded = image.take_for_export().unwrap();
    assert_eq!(
        recorded.snapshot_channel(APID).unwrap().pixels[0],
        SCHEDULED
    );
    assert_eq!(image.for_display().channel_apids(), [] as [u16; 0]);
    reopened.shutdown();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_paused_scheduled_handoff_keeps_painted_frame_until_resume() {
    const GREY: u8 = 71;
    const SIZE: i32 = 128;
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    push(&image, HEIGHT, GREY);
    view.drain_new_lines();

    // Snapshot the child synchronously so the test observes GTK's
    // cached frame without depending on the window's refresh rate.
    let area = &view.drawing_area;
    let draws = Rc::new(Cell::new(0));
    let count = Rc::clone(&draws);
    let renderer = Rc::clone(&view.renderer);
    area.set_draw_func(move |_, cr, width, height| {
        count.set(count.get() + 1);
        let _ = renderer.borrow().render(cr, width, height);
    });
    let parent = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    parent.append(area);
    let window = gtk4::Window::builder().child(&parent).build();
    window.present();
    parent.allocate(SIZE, SIZE, -1, None);
    let snapshot = || parent.snapshot_child(area, &gtk4::Snapshot::new());
    snapshot();
    let initial = draws.get();
    assert!(initial > 0);
    view.set_paused(true);
    image.begin_scheduled_pass();
    view.drain_new_lines();
    assert_eq!(view.known_apids(), [] as [u16; 0]);
    assert!(view.snapshot_for_export().is_none());
    snapshot();
    assert_eq!(draws.get(), initial);
    view.set_paused(false);
    snapshot();
    assert_eq!(draws.get(), initial + 1);
    view.shutdown();
    window.close();
}
