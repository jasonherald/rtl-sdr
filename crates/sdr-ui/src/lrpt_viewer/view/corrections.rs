//! Repaint rows amended by a late Meteor packet.

use super::LrptImageView;

impl LrptImageView {
    // A correction only touches the last group that was published at
    // the time. At most eight previously drawn rows per APID need repainting.
    pub(super) fn rewind_corrected_rows(&self) {
        let mut renderer = self.renderer.borrow_mut();
        for (&apid, seen) in self.last_seen_lines.borrow_mut().iter_mut() {
            *seen = seen.saturating_sub(sdr_lrpt::image::MCU_SIDE);
            renderer.rewind_tail(apid, *seen);
        }
        if let Some(recipe) = renderer.active_composite() {
            renderer.mark_composite_pending(recipe);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{IMAGE_WIDTH, LrptImage, LrptImageView, PendingChannel};
    use sdr_lrpt::image::MCU_SIDE;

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
            image.push_line(APID, &[11; IMAGE_WIDTH]);
        }
        view.drain_new_lines();
        // Simulate the DSP changing the previously drawn group after
        // revision lookup, then publishing a new group before row collection.
        image.correct_last_group(APID, &vec![22; MCU_SIDE * IMAGE_WIDTH]);
        for _ in 0..MCU_SIDE {
            image.push_line(APID, &[33; IMAGE_WIDTH]);
        }
        let stale = PendingChannel {
            apid: APID,
            already: MCU_SIDE,
            pixels: vec![33; MCU_SIDE * IMAGE_WIDTH],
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
        for (row, expected) in [(0, 22), (MCU_SIDE, 33)] {
            let start = row * stride;
            let pixel = u32::from_ne_bytes(pixels[start..start + 4].try_into().expect("pixel"));
            assert_eq!(pixel & 0xff, expected);
        }
        view.shutdown();
    }
}
