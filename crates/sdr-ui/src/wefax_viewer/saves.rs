//! Manual exports and completed charts share the same local timestamp
//! and the same atomic filename reservation.

use super::{Cell, Path, PathBuf, Rc, ViewerError, WefaxSnapshot, gio, glib};
use crate::sidebar::satellites_recorder::wefax_output_path;
use std::fs::File;
use std::io::ErrorKind;
use tempfile::NamedTempFile;

/// All open viewers and auto-save share the application's counter.
#[derive(Clone)]
pub(crate) struct ChartSaves {
    pending: Rc<Cell<usize>>,
    output: Rc<dyn Fn() -> PathBuf>,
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
        }
    }

    pub(crate) fn in_progress(&self) -> bool {
        self.pending.get() != 0
    }

    pub(crate) fn begin(&self) -> PendingSave {
        self.pending.set(self.pending.get() + 1);
        PendingSave(Rc::clone(&self.pending))
    }

    pub(crate) fn save(
        &self,
        chart: WefaxSnapshot,
        on_complete: impl FnOnce(Result<PathBuf, ViewerError>) + 'static,
    ) {
        let path = (self.output)();
        self.save_at(path, chart, on_complete);
    }

    fn save_at(
        &self,
        path: PathBuf,
        chart: WefaxSnapshot,
        on_complete: impl FnOnce(Result<PathBuf, ViewerError>) + 'static,
    ) {
        // Count before dispatch so a tray Quit in the same main-loop
        // iteration sees the save. Keep filesystem work off GTK.
        let pending = self.begin();
        let worker = gio::spawn_blocking(move || save_chart(&path, &chart));
        glib::spawn_future_local(async move {
            let result = worker.await.unwrap_or_else(|error| {
                tracing::warn!("WEFAX save worker panicked: {error:?}");
                Err(ViewerError::InvalidBuffer(
                    "WEFAX save worker panicked".into(),
                ))
            });
            drop(pending);
            on_complete(result);
        });
    }
}

fn save_chart(base: &Path, chart: &WefaxSnapshot) -> Result<PathBuf, ViewerError> {
    save_png(base, |file| {
        super::encode_gray_png(file, &chart.pixels, chart.width, chart.height)
    })
}

/// Keep incomplete data in a unique temporary file on the same filesystem.
/// No failure path ever unlinks a generated chart name.
fn save_png(
    base: &Path,
    encode: impl FnOnce(&mut File) -> Result<(), ViewerError>,
) -> Result<PathBuf, ViewerError> {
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
fn publish_chart(base: &Path, mut staged: NamedTempFile) -> Result<PathBuf, ViewerError> {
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
        match staged.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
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
