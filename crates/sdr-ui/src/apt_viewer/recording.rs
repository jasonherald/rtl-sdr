//! One bounded APT pass belongs to the recorder. A window is an optional
//! preview and can be cleared, closed or recreated independently.

use super::{
    AptImage, AptImageView, AptLine, BrightnessMode, MAX_LINES, ViewerError, export_snapshot_async,
    plain_toast, show_toast_in,
};
use crate::state::AppState;
use gtk4::prelude::ObjectExt;
use gtk4::prelude::WidgetExt;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

#[derive(Default)]
pub(crate) struct AptRecording {
    pass: RefCell<Option<Pass>>,
    pending: Cell<usize>,
    failed: RefCell<VecDeque<AptExport>>,
}

struct Pass {
    image: Arc<AptImage>,
    rotate_180: bool,
    receiving: bool,
}

pub(crate) struct AptExport {
    image: Arc<AptImage>,
    path: PathBuf,
    rotate_180: bool,
}

impl AptRecording {
    pub(crate) fn start(&self, rotate_180: bool) {
        self.pass.replace(Some(Pass {
            image: Arc::new(AptImage::with_capacity(Instant::now(), MAX_LINES)),
            rotate_180,
            receiving: true,
        }));
    }

    pub(crate) fn in_progress(&self) -> bool {
        self.pending.get() > 0
            || self.has_failed()
            || self
                .pass
                .borrow()
                .as_ref()
                .is_some_and(|pass| pass.receiving)
    }

    pub(crate) fn has_failed(&self) -> bool {
        !self.failed.borrow().is_empty()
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
    pub(crate) fn finish(&self, path: PathBuf) -> Option<AptExport> {
        let mut slot = self.pass.borrow_mut();
        let pass = slot.as_mut().filter(|pass| pass.receiving)?;
        pass.receiving = false;
        self.pending.set(self.pending.get() + 1);
        Some(AptExport {
            image: Arc::clone(&pass.image),
            path,
            rotate_180: pass.rotate_180,
        })
    }

    fn retry_next(&self) -> Option<AptExport> {
        let export = self.failed.borrow_mut().pop_front()?;
        self.pending.set(self.pending.get() + 1);
        Some(export)
    }

    /// The worker owns its original destination and image even if another
    /// pass has since taken over the viewer. Never queue an empty pass.
    fn complete(&self, export: AptExport, success: bool) -> bool {
        self.pending.set(self.pending.get() - 1);
        let mut slot = self.pass.borrow_mut();
        let current = slot
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(&p.image, &export.image));
        if current && (success || export.image.is_empty()) {
            *slot = None;
        }
        if !success && !export.image.is_empty() {
            self.failed.borrow_mut().push_back(export);
        }
        current && success
    }

    fn refresh_retry(&self, banner: &adw::Banner) {
        let label = self.failed.borrow().front().map(|export| {
            let name = export
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            format!("Unsaved APT recording — {name}")
        });
        banner.set_revealed(label.is_some());
        if let Some(label) = label {
            banner.set_title(&label);
        }
    }
}

impl AptExport {
    pub(crate) fn write(
        self,
        state: &Rc<AppState>,
        done: impl FnOnce(bool, Result<(), ViewerError>) + 'static,
    ) {
        let state = Rc::clone(state);
        export_snapshot_async(
            Arc::clone(&self.image),
            self.path.clone(),
            BrightnessMode::default(),
            self.rotate_180,
            move |result| {
                let retire = state.apt_recording.complete(self, result.is_ok());
                if let Some(view) = state.apt_viewer.borrow().as_ref() {
                    state.apt_recording.refresh_retry(&view.retry);
                }
                done(retire, result);
            },
        );
    }
}

/// Retry always uses the failed pass, even after Clear, new rows or another AOS.
pub(super) fn connect_retry(view: &AptImageView, window: &adw::Window, state: &Rc<AppState>) {
    state.apt_recording.refresh_retry(&view.retry);
    let weak = Rc::downgrade(state);
    let window = window.downgrade();
    view.retry.connect_button_clicked(move |banner| {
        let Some(state) = weak.upgrade() else { return };
        let Some(export) = state.apt_recording.retry_next() else {
            return;
        };
        state.apt_recording.refresh_retry(banner);
        let path = export.path.clone();
        let window = window.clone();
        export.write(&state, move |_, result| {
            let message = match result {
                Ok(()) => format!("Saved {}", path.display()),
                Err(error) => format!("PNG retry failed: {error}"),
            };
            if let Some(window) = window.upgrade() {
                show_toast_in(&window, plain_toast(&message));
            }
        });
    });
}

#[cfg(test)]
mod tests;
