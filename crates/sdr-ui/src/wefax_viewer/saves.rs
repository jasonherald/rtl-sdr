//! Manual exports and completed charts share the same local timestamp
//! and the same atomic filename reservation.

use super::{Cell, Path, PathBuf, Rc, RefCell, Thumbnail, ViewerError, WefaxSnapshot, gio, glib};
use crate::sidebar::satellites_recorder::wefax_output_path;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex, PoisonError};
use tempfile::NamedTempFile;

const SAVED_THUMBNAIL_MAX_WIDTH: usize = 56;

#[derive(Clone)]
pub(crate) struct PublishedChart {
    pub(crate) path: PathBuf,
    pub(crate) sequence: u64,
    original: Option<std::fs::Metadata>,
}

impl PublishedChart {
    /// Check the original file and its contents' modification time just
    /// before launching. A deleted PNG's name can be reused by a later save.
    pub(crate) fn verified_path(self) -> Result<PathBuf, String> {
        let current = std::fs::symlink_metadata(&self.path).map_err(|err| err.to_string())?;
        let Some(original) = self.original else {
            return Err("Could not verify the saved PNG.".into());
        };
        if !current.is_file()
            || current.dev() != original.dev()
            || current.ino() != original.ino()
            || current.len() != original.len()
            || current.mtime() != original.mtime()
            || current.mtime_nsec() != original.mtime_nsec()
        {
            return Err("The saved PNG has changed or been replaced.".into());
        }
        Ok(self.path)
    }
}

type SavedHandler = Rc<dyn Fn(&PublishedChart, &Thumbnail)>;

/// All open viewers and auto-save share the application's counter and history.
#[derive(Clone)]
pub(crate) struct ChartSaves {
    pending: Rc<Cell<usize>>,
    output: Rc<dyn Fn() -> PathBuf>,
    retry: Rc<glib::WeakRef<libadwaita::Toast>>,
    saved: Rc<RefCell<Option<SavedHandler>>>,
}

impl Default for ChartSaves {
    fn default() -> Self {
        Self::new(|| wefax_output_path(&jiff::ZonedDateTime::now()))
    }
}

pub(crate) struct PendingSave(Rc<Cell<usize>>);

impl Drop for PendingSave {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl ChartSaves {
    pub(crate) fn new(output: impl Fn() -> PathBuf + 'static) -> Self {
        Self {
            pending: Rc::default(),
            output: Rc::new(output),
            retry: Rc::default(),
            saved: Rc::default(),
        }
    }

    pub(crate) fn in_progress(&self) -> bool {
        self.pending.get() != 0
    }

    pub(crate) fn connect_saved(&self, handler: impl Fn(&PublishedChart, &Thumbnail) + 'static) {
        self.saved.replace(Some(Rc::new(handler)));
    }

    /// A full disk during unattended auto-catch must not queue an
    /// unbounded number of full-resolution charts behind the first toast.
    pub(crate) fn replace_retry(&self, toast: &libadwaita::Toast) {
        if let Some(previous) = self.retry.upgrade() {
            previous.dismiss();
        }
        self.retry.set(Some(toast));
    }

    #[cfg(test)]
    pub(crate) fn retry_toast(&self) -> Option<libadwaita::Toast> {
        self.retry.upgrade()
    }

    pub(crate) fn begin(&self) -> PendingSave {
        self.pending.set(self.pending.get() + 1);
        PendingSave(Rc::clone(&self.pending))
    }

    pub(crate) fn save(
        &self,
        chart: impl Into<Arc<WefaxSnapshot>>,
        on_complete: impl FnOnce(Result<PathBuf, ViewerError>) + 'static,
    ) {
        let path = (self.output)();
        self.save_at(path, chart.into(), on_complete);
    }

    fn save_at(
        &self,
        path: PathBuf,
        chart: Arc<WefaxSnapshot>,
        on_complete: impl FnOnce(Result<PathBuf, ViewerError>) + 'static,
    ) {
        // Count before dispatch so a tray Quit in the same main-loop
        // iteration sees the save. Keep filesystem work off GTK.
        let pending = self.begin();
        let saved = self.saved.borrow().clone();
        let preview = saved.is_some();
        let worker = gio::spawn_blocking(move || {
            let published = save_chart(&path, &chart)?;
            let thumb = preview.then(|| {
                let mut thumb = Thumbnail::new(chart.width, SAVED_THUMBNAIL_MAX_WIDTH);
                thumb.append(&chart);
                thumb
            });
            Ok((published, thumb))
        });
        glib::spawn_future_local(async move {
            let result = worker.await.unwrap_or_else(|error| {
                tracing::warn!("WEFAX save worker panicked: {error:?}");
                Err(ViewerError::InvalidBuffer(
                    "WEFAX save worker panicked".into(),
                ))
            });
            drop(pending);
            on_complete(result.map(|(published, thumb)| {
                if let (Some(saved), Some(thumb)) = (saved, thumb) {
                    saved(&published, &thumb);
                }
                published.path
            }));
        });
    }
}

fn save_chart(base: &Path, chart: &WefaxSnapshot) -> Result<PublishedChart, ViewerError> {
    save_png(base, |file| {
        super::encode_gray_png(file, &chart.pixels, chart.width, chart.height)
    })
}

/// Keep incomplete data in a unique temporary file on the same filesystem.
/// No failure path ever unlinks a generated chart name.
fn save_png(
    base: &Path,
    encode: impl FnOnce(&mut File) -> Result<(), ViewerError>,
) -> Result<PublishedChart, ViewerError> {
    let parent = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|source| ViewerError::Io {
        op: "create_dir_all",
        path: parent.to_owned(),
        source,
    })?;
    let mut staged = NamedTempFile::new_in(parent).map_err(|source| ViewerError::Io {
        op: "stage chart",
        path: parent.to_owned(),
        source,
    })?;
    encode(staged.as_file_mut())?;
    publish_chart(base, staged)
}

/// Claim a final filename only after the encoder succeeds. A collision
/// returns the same finished file for another attempt without re-encoding.
fn publish_chart(base: &Path, mut staged: NamedTempFile) -> Result<PublishedChart, ViewerError> {
    // Only the final filename claim and its sequence number must agree.
    // PNG encoding and thumbnail generation can finish in any order.
    static PUBLICATION: Mutex<u64> = Mutex::new(0);
    // Snapshot the finished file through its descriptor before the name
    // becomes visible. A metadata failure must never prevent a PNG save.
    let original = staged.as_file().metadata().ok();
    let stem = base
        .file_stem()
        .ok_or_else(|| ViewerError::InvalidBuffer("Missing WEFAX filename".into()))?;
    for suffix in 0..=u32::MAX {
        let candidate = if suffix == 0 {
            base.to_owned()
        } else {
            let mut name = stem.to_owned();
            name.push(format!("-{suffix}.png"));
            base.with_file_name(name)
        };
        let mut sequence = PUBLICATION.lock().unwrap_or_else(PoisonError::into_inner);
        match staged.persist_noclobber(&candidate) {
            Ok(_) => {
                *sequence += 1;
                return Ok(PublishedChart {
                    path: candidate,
                    sequence: *sequence,
                    original,
                });
            }
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => staged = err.file,
            Err(err) => {
                return Err(ViewerError::Io {
                    op: "publish chart",
                    path: candidate,
                    source: err.error,
                });
            }
        }
    }
    Err(ViewerError::Io {
        op: "publish chart",
        path: base.to_owned(),
        source: ErrorKind::AlreadyExists.into(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
