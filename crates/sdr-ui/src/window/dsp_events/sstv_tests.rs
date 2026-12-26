use super::*;
use crate::sstv_viewer::SstvImageView;
use crate::viewer::ViewerError;
use std::time::{Duration, Instant};

fn viewer() -> (Rc<AppState>, SstvImageView) {
    adw::init().expect("GTK display");
    let (tx, _) = std::sync::mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, std::sync::Arc::new(config));
    let view = attach_viewer(&state);
    (state, view)
}

fn attach_viewer(state: &AppState) -> SstvImageView {
    let view = SstvImageView::new();
    view.set_handle(state.sstv_image.handle());
    *state.sstv_viewer.borrow_mut() = Some(view.clone());
    view
}

fn export_pixels(view: &SstvImageView) -> Result<Vec<u32>, ViewerError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("exports/manual.png");
    let result = Rc::new(RefCell::new(None));
    let done = result.clone();
    view.export_png_async(path.clone(), move |r| *done.borrow_mut() = Some(r));
    let context = glib::MainContext::ref_thread_default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while result.borrow().is_none() {
        assert!(Instant::now() < deadline, "timed out exporting SSTV PNG");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    result.take().unwrap()?;
    Ok(read_png(&path))
}

fn read_png(path: &std::path::Path) -> Vec<u32> {
    let mut png =
        gtk4::cairo::ImageSurface::create_from_png(&mut std::fs::File::open(path).unwrap())
            .unwrap();
    png.data()
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_ne_bytes)
        .collect()
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_sstv_manual_png_includes_final_row_after_decoder_drains_handle() {
    adw::init().expect("GTK display");
    let (tune, _rx) = test_support::receiver();
    let ctx = test_support::dispatcher(tune, &sidebar::build_panels());
    let view = attach_viewer(&ctx.state);
    let handle = ctx.state.sstv_image.handle();
    handle.write_line(0, 2, 2, &[[255, 0, 0]; 2]);
    handle_dsp_message(DspToUi::SstvLineDecoded(0), &ctx);
    handle.write_line(1, 2, 2, &[[0, 255, 0]; 2]);
    let image = handle.take_completed().unwrap();
    // The next VIS has arrived but has no rows when GTK catches up.
    handle.discard_in_flight();
    handle_dsp_message(DspToUi::SstvLineDecoded(1), &ctx);
    handle_dsp_message(DspToUi::SstvImageComplete(image), &ctx);
    handle_dsp_message(
        DspToUi::SstvVisDetected {
            mode_label: "Robot 36",
            start: sdr_core::messages::SstvImageStart::Vis,
        },
        &ctx,
    );
    let frames = ctx.state.sstv_completed_images.borrow();
    let saved = frames.borrow();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].pixels,
        [[255, 0, 0], [255, 0, 0], [0, 255, 0], [0, 255, 0]]
    );
    drop(saved);
    assert_eq!(
        export_pixels(&view).unwrap(),
        [0xffff_0000, 0xffff_0000, 0xff00_ff00, 0xff00_ff00]
    );
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_sstv_queued_completions_preserve_newer_rows_and_pass_save_order() {
    let (state, view) = viewer();
    let handle = state.sstv_image.handle();
    handle.write_line(0, 1, 1, &[[1; 3]]);
    let first = handle.take_completed().unwrap();
    handle.write_line(0, 1, 1, &[[2; 3]]);
    let second = handle.take_completed().unwrap();
    handle.write_line(0, 1, 1, &[[3; 3]]);
    view.update_from_handle(&handle);
    on_sstv_image_complete(&state, first);
    assert_eq!(export_pixels(&view).unwrap(), [0xff03_0303]);
    let third = handle.take_completed().unwrap();
    on_sstv_image_complete(&state, second);
    assert_eq!(export_pixels(&view).unwrap(), [0xff03_0303]);
    on_sstv_image_complete(&state, third);
    let frames = state.sstv_completed_images.borrow();
    let saved = frames.borrow();
    let rows: Vec<_> = saved.iter().map(|image| image.pixels[0]).collect();
    assert_eq!(rows, [[1; 3], [2; 3], [3; 3]]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_sstv_clear_and_close_keep_completed_images_for_pass_saving() {
    let (state, view) = viewer();
    let handle = state.sstv_image.handle();
    handle.write_line(0, 1, 1, &[[42; 3]]);
    view.update_from_handle(&handle);
    let image = handle.take_completed().unwrap();
    view.clear();
    on_sstv_image_complete(&state, image);
    assert!(matches!(
        export_pixels(&view),
        Err(ViewerError::EmptyChannel { .. })
    ));

    state.sstv_viewer.borrow_mut().take();
    handle.write_line(0, 1, 1, &[[43; 3]]);
    on_sstv_image_complete(&state, handle.take_completed().unwrap());
    let frames = state.sstv_completed_images.borrow();
    let saved = frames.borrow();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].pixels, [[42; 3]]);
    assert_eq!(saved[1].pixels, [[43; 3]]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_sstv_paused_viewer_buffers_a_whole_frame_without_line_refreshes() {
    let (state, view) = viewer();
    let handle = state.sstv_image.handle();
    view.set_paused(true);
    handle.write_line(0, 1, 1, &[[0, 0, 255]]);
    on_sstv_image_complete(&state, handle.take_completed().unwrap());
    assert!(view.is_paused());
    assert_eq!(export_pixels(&view).unwrap(), [0xff00_00ff]);
    view.set_paused(false);
    assert_eq!(export_pixels(&view).unwrap(), [0xff00_00ff]);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_sstv_manual_png_preserves_transparency_and_pass_png_keeps_black_padding() {
    let (state, view) = viewer();
    let handle = state.sstv_image.handle();
    handle.write_line(0, 2, 2, &[[10, 11, 12], [253, 254, 255]]);
    view.update_from_handle(&handle);
    assert_eq!(
        export_pixels(&view).unwrap(),
        [0xff0a_0b0c, 0xfffd_feff, 0, 0]
    );
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pass");
    let image = handle.take_completed().unwrap();
    assert_eq!(
        crate::window::satellites::save_sstv_batch(&pass, &[image], 0),
        (1, vec![])
    );
    assert_eq!(
        read_png(&pass.join("img0.png")),
        [0xff0a_0b0c, 0xfffd_feff, 0xff00_0000, 0xff00_0000]
    );
}
