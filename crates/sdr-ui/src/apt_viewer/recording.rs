//! One bounded APT pass belongs to the recorder. A window is an optional
//! preview and can be cleared, closed or recreated independently.

use super::{AptImage, AptImageView, AptLine, MAX_LINES};
use gtk4::prelude::WidgetExt;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Instant;

#[derive(Default)]
pub(crate) struct AptRecording {
    pass: RefCell<Option<Pass>>,
    pending: Cell<usize>,
}

struct Pass {
    image: Arc<AptImage>,
    norad_id: u32,
    aos: jiff::Timestamp,
    rotate_180: bool,
    receiving: bool,
}

pub(crate) struct AptExport {
    pub(crate) image: Arc<AptImage>,
    pub(crate) norad_id: u32,
    pub(crate) aos: jiff::Timestamp,
}

impl AptRecording {
    pub(crate) fn start(&self, norad_id: u32, aos: jiff::Timestamp, rotate_180: bool) {
        self.pass.replace(Some(Pass {
            image: Arc::new(AptImage::with_capacity(Instant::now(), MAX_LINES)),
            norad_id,
            aos,
            rotate_180,
            receiving: true,
        }));
    }

    pub(crate) fn in_progress(&self) -> bool {
        self.pending.get() > 0
            || self
                .pass
                .borrow()
                .as_ref()
                .is_some_and(|pass| pass.receiving)
    }

    pub(crate) fn push_line(&self, line: &AptLine) {
        if let Some(pass) = self.pass.borrow_mut().as_mut()
            && pass.receiving
            && pass.image.len() < MAX_LINES
        {
            // The image is shared with a worker only after reception ends.
            Arc::make_mut(&mut pass.image).push_line(line, Instant::now());
        }
    }

    pub(super) fn restore_view(&self, view: &AptImageView) {
        let pass = self.pass.borrow();
        let Some(pass) = pass.as_ref() else { return };
        let mut renderer = view.renderer.borrow_mut();
        renderer.set_rotate_180(pass.rotate_180);
        for row in pass.image.lines() {
            renderer.push_line(&AptLine {
                pixels: row.pixels,
                raw_samples: row.raw_samples,
                sync_quality: row.sync_quality,
                ..AptLine::default()
            });
        }
        drop(renderer);
        view.drawing_area().queue_draw();
    }

    /// Freeze the image at LOS. A later AOS can start immediately, even if
    /// the previous PNG is still encoding.
    pub(crate) fn finish(&self) -> Option<AptExport> {
        let mut slot = self.pass.borrow_mut();
        let pass = slot.as_mut().filter(|pass| pass.receiving)?;
        pass.receiving = false;
        self.pending.set(self.pending.get() + 1);
        Some(AptExport {
            image: Arc::clone(&pass.image),
            norad_id: pass.norad_id,
            aos: pass.aos,
        })
    }

    /// Only a successful save of the current pass may retire its viewer.
    /// Keep a failed image available for manual export until the next AOS.
    pub(crate) fn complete(&self, export: &AptExport, success: bool) -> bool {
        self.pending.set(self.pending.get() - 1);
        let mut slot = self.pass.borrow_mut();
        if success
            && slot
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(&p.image, &export.image))
        {
            *slot = None;
            return true;
        }
        false
    }
}
