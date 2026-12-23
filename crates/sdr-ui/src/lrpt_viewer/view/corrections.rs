//! Repaint rows amended by a late Meteor packet.

use super::LrptImageView;

impl LrptImageView {
    // A correction only touches the last group that was published at
    // the time. At most eight previously drawn rows per APID need repainting.
    pub(super) fn rewind_corrected_rows(&self) {
        let mut renderer = self.renderer.borrow_mut();
        for seen in self.last_seen_lines.borrow_mut().values_mut() {
            *seen = seen.saturating_sub(sdr_lrpt::image::MCU_SIDE);
        }
        if renderer.is_composite_active() {
            renderer.invalidate_composite_build();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{IMAGE_WIDTH, LrptImage, LrptImageView, PendingChannel};
    use sdr_lrpt::image::MCU_SIDE;

    const ORIGINAL: u8 = 11;
    const CORRECTED: u8 = 22;
    const APPENDED: u8 = 33;

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_correction_during_collection_preserves_original_watermark() {
        const APID: u16 = 64;
        libadwaita::init().expect("init");
        let image = LrptImage::new();
        let view = LrptImageView::new(image.clone());
        for _ in 0..MCU_SIDE {
            image.push_line(APID, &[ORIGINAL; IMAGE_WIDTH]);
        }
        view.drain_new_lines();
        // Simulate the DSP changing the previously drawn group after
        // revision lookup, then publishing a new group before row collection.
        image.correct_last_group(APID, &vec![CORRECTED; MCU_SIDE * IMAGE_WIDTH]);
        for _ in 0..MCU_SIDE {
            image.push_line(APID, &[APPENDED; IMAGE_WIDTH]);
        }
        let stale = PendingChannel {
            apid: APID,
            already: MCU_SIDE,
            pixels: vec![APPENDED; MCU_SIDE * IMAGE_WIDTH],
        };
        assert!(!view.push_pending_channels(vec![stale]));
        assert_eq!(view.last_seen_lines.borrow()[&APID], MCU_SIDE);
        view.drain_new_lines();
        assert_eq!(view.renderer.borrow().n_lines(APID), 2 * MCU_SIDE);
        let (_dir, path) = crate::test_util::test_output_path("lrpt-late-group.png");
        view.renderer.borrow().export_png(&path).expect("export");
        let mut file = std::fs::File::open(path).expect("read");
        let mut surface = gtk4::cairo::ImageSurface::create_from_png(&mut file).expect("PNG");
        let stride = usize::try_from(surface.stride()).expect("stride");
        let pixels = surface.data().expect("pixels");
        for (row, expected) in [(0, CORRECTED), (MCU_SIDE, APPENDED)] {
            let start = row * stride;
            let pixel = u32::from_ne_bytes(pixels[start..start + 4].try_into().expect("pixel"));
            assert_eq!(pixel & 0xff, u32::from(expected));
        }
        view.shutdown();
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_paused_correction_discovers_channels_and_keeps_last_surface_after_stop() {
        const EXTRA_APID: u16 = 68;
        libadwaita::init().expect("init");
        let image = LrptImage::new();
        let view = LrptImageView::new(image.clone());
        let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
        for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
            for _ in 0..MCU_SIDE {
                image.push_line(id, &[ORIGINAL; IMAGE_WIDTH]);
            }
        }
        view.drain_new_lines();
        assert!(view.renderer.borrow_mut().set_composite(recipe, &image));
        view.set_paused(true);
        image.correct_last_group(recipe.r_apid, &vec![CORRECTED; MCU_SIDE * IMAGE_WIDTH]);
        image.push_line(EXTRA_APID, &[APPENDED; IMAGE_WIDTH]);
        view.drain_new_lines();
        assert!(view.known_apids().contains(&EXTRA_APID));
        assert_eq!(view.cached_composite_min_height(), None);
        assert!(view.set_composite(recipe));
        let _stopped = image.take_for_export().expect("pass");
        view.set_paused(false);
        view.drain_new_lines();
        assert!(view.renderer.borrow().has_composite_cache());
        view.shutdown();
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_correction_followed_by_detach_keeps_every_displayed_row() {
        const APIDS: [u16; 2] = [64, 65];
        libadwaita::init().expect("init");
        let image = LrptImage::new();
        let view = LrptImageView::new(image.clone());
        for id in APIDS {
            for _ in 0..MCU_SIDE {
                image.push_line(id, &[ORIGINAL; IMAGE_WIDTH]);
            }
        }
        view.drain_new_lines();
        image.correct_last_group(APIDS[0], &vec![CORRECTED; MCU_SIDE * IMAGE_WIDTH]);
        let _pass = image.take_for_export().expect("pass");
        view.drain_new_lines();
        for id in APIDS {
            assert_eq!(view.renderer.borrow().n_lines(id), MCU_SIDE);
        }
        view.shutdown();
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_paused_first_preview_retries_once_after_correction() {
        check_paused_first_preview(false);
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_paused_first_preview_retries_after_correction_and_stop() {
        check_paused_first_preview(true);
    }

    fn check_paused_first_preview(stop_before_retry: bool) {
        use crate::lrpt_viewer::window::maybe_rebuild_composite;
        use std::time::{Duration, Instant};
        const TIMEOUT: Duration = Duration::from_secs(5);
        const POLL: Duration = Duration::from_millis(1);

        libadwaita::init().expect("init");
        let image = LrptImage::new();
        let view = LrptImageView::new(image.clone());
        let recipe = crate::lrpt_viewer::COMPOSITE_CATALOG[0];
        for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
            for _ in 0..MCU_SIDE {
                image.push_line(id, &[ORIGINAL; IMAGE_WIDTH]);
            }
        }
        view.drain_new_lines();
        assert!(view.set_composite(recipe));
        view.set_paused(true);
        // Hold the main context until the first result is stale.
        image.correct_last_group(recipe.r_apid, &vec![CORRECTED; MCU_SIDE * IMAGE_WIDTH]);
        view.drain_new_lines();
        assert!(!view.keep_paused_composite(recipe));
        if stop_before_retry {
            let stopped = image.take_for_export().expect("pass");
            image.reset_decoder();
            maybe_rebuild_composite(&view);
            assert!(!view.keep_paused_composite(recipe));
            image.retain_manual(&stopped);
        }
        maybe_rebuild_composite(&view);
        assert!(view.keep_paused_composite(recipe));
        let token = view.renderer.borrow().composite_gen();
        assert!(view.set_composite(recipe));
        assert_eq!(view.renderer.borrow().composite_gen(), token);
        let context = gtk4::glib::MainContext::ref_thread_default();
        let deadline = Instant::now() + TIMEOUT;
        while !view.renderer.borrow().has_composite_cache() {
            assert!(Instant::now() < deadline, "first preview timed out");
            if !context.iteration(false) {
                std::thread::sleep(POLL);
            }
        }
        assert!(view.set_composite(recipe));
        assert_eq!(view.renderer.borrow().composite_gen(), token);
        view.shutdown();
    }
}
