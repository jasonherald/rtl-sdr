//! One bounded APT pass belongs to the recorder. A window is an optional
//! preview and can be cleared, closed or recreated independently.

use super::{
    AptImage, AptImageView, AptLine, BrightnessMode, MAX_LINES, ViewerError, plain_toast,
    png_parent, render_apt_surface, run_png_worker, show_toast_in,
};
use crate::state::AppState;
use gtk4::prelude::ObjectExt;
use gtk4::prelude::WidgetExt;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// Each full image holds about 20 MiB of uncompressed samples. Keep
/// retries bounded during unattended recording on an unwritable disk.
pub(crate) const MAX_FAILED_EXPORTS: usize = 4;

pub(crate) struct SaveOutcome {
    pub(crate) lines: usize,
    pub(crate) saved: bool,
    pub(crate) retire: bool,
    pub(crate) message: String,
}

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
        let Some(pass) = pass.as_ref().filter(|p| p.receiving) else {
            return;
        };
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
    fn complete(&self, export: AptExport, result: Result<(), ViewerError>) -> SaveOutcome {
        self.pending.set(self.pending.get() - 1);
        let current = self
            .pass
            .borrow_mut()
            .take_if(|p| Arc::ptr_eq(&p.image, &export.image))
            .is_some();
        let lines = export.image.len();
        let saved = result.is_ok();
        let retire = current && saved;
        let message = match result {
            Ok(()) => {
                tracing::info!("APT PNG saved to {}", export.path.display());
                format!("Pass complete — image saved to {}", export.path.display())
            }
            Err(error) if export.image.is_empty() => {
                format!("No APT image to save: {error}")
            }
            Err(error) => {
                tracing::warn!(
                    "APT PNG export to {} failed: {error}",
                    export.path.display()
                );
                self.queue_retry(export, &error)
            }
        };
        SaveOutcome {
            lines,
            saved,
            retire,
            message,
        }
    }

    fn queue_retry(&self, export: AptExport, error: &ViewerError) -> String {
        let mut failed = self.failed.borrow_mut();
        let mut message = match error {
            ViewerError::Io { source, .. }
                if source.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                format!(
                    "PNG save failed. Move the existing file at {} and use Retry PNG in the APT viewer.",
                    export.path.display()
                )
            }
            _ => format!("PNG save failed: {error}. Use Retry PNG in the APT viewer."),
        };
        if failed.len() >= MAX_FAILED_EXPORTS
            && let Some(oldest) = failed.pop_front()
        {
            tracing::warn!(path = ?oldest.path, "APT retry queue full, discarding oldest failed pass");
            message = format!(
                "Retry queue full. Discarded {}. {message}",
                oldest.path.display()
            );
        }
        failed.push_back(export);
        message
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

/// Stage the complete image next to its destination. A file restored
/// between attempts must survive a retry, including a racing restore.
fn save_recording(image: &AptImage, path: &Path, rotate_180: bool) -> Result<(), ViewerError> {
    let surface = render_apt_surface(image, BrightnessMode::default(), rotate_180)?;
    let parent = png_parent(path)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(|source| ViewerError::Io {
        op: "stage APT image",
        path: parent.to_owned(),
        source,
    })?;
    surface.write_to_png(staged.as_file_mut())?;
    staged
        .persist_noclobber(path)
        .map_err(|err| ViewerError::Io {
            op: "save APT image",
            path: path.to_owned(),
            source: err.error,
        })?;
    Ok(())
}

impl AptExport {
    pub(crate) fn write(self, state: &Rc<AppState>, done: impl FnOnce(SaveOutcome) + 'static) {
        let state = Rc::clone(state);
        let image = Arc::clone(&self.image);
        let path = self.path.clone();
        let rotate_180 = self.rotate_180;
        run_png_worker(
            move || save_recording(&image, &path, rotate_180),
            move |result| {
                let outcome = state.apt_recording.complete(self, result);
                if let Some(view) = state.apt_viewer.borrow().as_ref() {
                    state.apt_recording.refresh_retry(&view.retry);
                }
                done(outcome);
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
        let window = window.clone();
        export.write(&state, move |outcome| {
            if let Some(window) = window.upgrade() {
                show_toast_in(&window, plain_toast(&outcome.message));
            }
        });
    });
}

#[cfg(test)]
mod tests;
