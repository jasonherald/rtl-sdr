use super::*;

/// Build an `SstvSnapshot` with `lines_written` rows of solid grey
/// (so writes are deterministic). PD-family modes (PD120 / PD180
/// / PD240) all use width 640.
fn snap(width: u32, height: u32, lines_written: u32) -> SstvSnapshot {
    let n = (width as usize) * (lines_written as usize);
    SstvSnapshot {
        width,
        height,
        pixels: vec![[0x80, 0x80, 0x80]; n],
        lines_written,
    }
}

#[test]
fn renderer_initial_state_is_empty() {
    let r = SstvImageRenderer::new();
    assert!(r.surface.is_none());
    assert_eq!(r.width, 0);
    assert_eq!(r.height, 0);
    assert_eq!(r.lines_written, 0);
    assert!(r.last_snapshot.is_none());
}

#[test]
fn renderer_first_snapshot_allocates_surface() {
    let mut r = SstvImageRenderer::new();
    let changed = r.update_from_snapshot(snap(640, 496, 1));
    assert!(
        changed,
        "first snapshot with one line should report changed"
    );
    assert!(
        r.surface.is_some(),
        "surface should allocate on first update"
    );
    assert_eq!(r.width, 640);
    assert_eq!(r.height, 496);
    assert_eq!(r.lines_written, 1);
    assert!(r.last_snapshot.is_some());
}

#[test]
fn renderer_incremental_advances_only_by_delta() {
    // Two updates, each advancing the line counter, should be
    // additive without re-painting already-written rows.
    let mut r = SstvImageRenderer::new();
    let _ = r.update_from_snapshot(snap(640, 496, 100));
    assert_eq!(r.lines_written, 100);

    let changed = r.update_from_snapshot(snap(640, 496, 250));
    assert!(changed, "advancing should report changed");
    assert_eq!(r.lines_written, 250);
}

#[test]
fn renderer_no_advance_reports_unchanged() {
    let mut r = SstvImageRenderer::new();
    let _ = r.update_from_snapshot(snap(640, 496, 100));

    let changed = r.update_from_snapshot(snap(640, 496, 100));
    assert!(!changed, "same lines_written should report unchanged");
    assert_eq!(r.lines_written, 100);
}

#[test]
fn renderer_same_dimension_rollover_clears_for_new_image() {
    // Same-dimensions rollover (PD120 → PD120, or PD120 → PD180,
    // or any other PD-family mode swap) starts a fresh image —
    // slowrx resets the line counter on the new VIS detection.
    // The renderer must detect the rollover and clear stale
    // rows. Per CR round 1 #7 on PR #599; this test pins that fix.
    let mut r = SstvImageRenderer::new();
    let _ = r.update_from_snapshot(snap(640, 496, 496)); // full first image
    assert_eq!(r.lines_written, 496);

    // New image starts: lines_written drops back to 1.
    let changed = r.update_from_snapshot(snap(640, 496, 1));
    assert!(changed, "rollover with one new line should report changed");
    assert_eq!(r.lines_written, 1, "counter reset to new image's progress");
}

#[test]
fn renderer_repaints_when_a_same_size_frame_replaces_every_row_at_once() {
    let mut renderer = SstvImageRenderer::new();
    assert!(renderer.update_from_snapshot(snap(2, 2, 2)));
    let mut next = snap(2, 2, 2);
    next.pixels[0] = [255, 0, 0];
    next.pixels[3] = [0, 255, 0];
    assert!(renderer.update_from_snapshot(next.clone()));
    assert_eq!(renderer.snapshot_for_export().unwrap().pixels, next.pixels);
    let data = renderer.surface.as_mut().unwrap().data().unwrap();
    assert_eq!(&data[..4], &[0, 0, 255, 255]);
    assert_eq!(&data[12..], &[0, 255, 0, 255]);
}

#[test]
fn renderer_dimension_change_rebuilds_surface() {
    // PD-family (640×496) → some hypothetical 320×240 mode
    // would resize. Surface gets rebuilt; old contents discarded.
    let mut r = SstvImageRenderer::new();
    let _ = r.update_from_snapshot(snap(640, 496, 100));
    let _ = r.update_from_snapshot(snap(320, 240, 50));
    assert_eq!(r.width, 320);
    assert_eq!(r.height, 240);
    assert_eq!(r.lines_written, 50);
}

#[test]
fn renderer_clear_resets_to_empty() {
    let mut r = SstvImageRenderer::new();
    let _ = r.update_from_snapshot(snap(640, 496, 100));
    r.clear();
    assert_eq!(r.lines_written, 0);
    assert!(r.last_snapshot.is_none());
}

#[test]
fn mode_subtitle_says_how_the_image_started() {
    use sdr_core::messages::SstvImageStart;
    assert_eq!(
        sstv_mode_subtitle("Robot 36", SstvImageStart::Vis),
        "Robot 36"
    );
    assert_eq!(
        sstv_mode_subtitle("Robot 36", SstvImageStart::LostVis),
        "Robot 36 (VIS lost, assumed)"
    );
    assert_eq!(
        sstv_mode_subtitle("Robot 36", SstvImageStart::SyncRhythm),
        "Robot 36 (no VIS, from sync)"
    );
}

#[test]
fn sstv_invalid_geometry_never_truncates_an_existing_export() {
    let (_dir, path) = crate::test_util::test_output_path("sstv.png");
    std::fs::write(&path, b"existing").unwrap();
    for count in [1, 3, 5] {
        assert!(matches!(
            write_sstv_rgb_png(&path, &vec![[7; 3]; count], 2, 2),
            Err(ViewerError::InvalidBuffer(_))
        ));
    }
    assert!(matches!(
        write_sstv_rgb_png(&path, &[[7; 3]], 1, 0),
        Err(ViewerError::EmptyChannel { .. })
    ));
    assert!(matches!(
        write_sstv_rgb_png(&path, &[[7; 3]], u32::MAX, 1),
        Err(ViewerError::DimensionTooLarge { .. })
    ));
    let mut incomplete = snap(2, 2, 1);
    incomplete.pixels.pop();
    assert!(matches!(
        export::write_snapshot(&path, &incomplete),
        Err(ViewerError::InvalidBuffer(_))
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"existing");
}
