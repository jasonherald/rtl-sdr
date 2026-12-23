//! Only the detached pass crosses into the worker. Build composites one
//! at a time and keep only the missing output names for a retry.

use super::super::{COMPOSITE_CATALOG, CompositeRecipe, export};
use crate::viewer::ViewerError;
use sdr_lrpt::image::IMAGE_WIDTH;
use sdr_radio::lrpt_image::LrptImage;
use std::fs::{self, File, Metadata};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Output {
    Channel(u16),
    Composite(CompositeRecipe),
}

impl Output {
    fn filename(self) -> String {
        match self {
            Self::Channel(id) => format!("apid{id}.png"),
            Self::Composite(recipe) => {
                let slug = recipe.name.replace(' ', "-").replace(['/', '\\'], "_");
                format!("composite-{slug}.png")
            }
        }
    }

    fn render(self, image: &LrptImage) -> Result<gtk4::cairo::ImageSurface, ViewerError> {
        // The worker owns a detached image. No live DSP writer uses this lock.
        image.with_assembler(|a| match self {
            Self::Channel(id) => {
                let channel = a
                    .channel(id)
                    .ok_or_else(|| ViewerError::InvalidBuffer(format!("Missing APID {id}")))?;
                export::render_greyscale(&channel.pixels, IMAGE_WIDTH, channel.lines)
            }
            Self::Composite(recipe) => {
                let (width, height, rgb) = a
                    .composite_rgb(recipe.r_apid, recipe.g_apid, recipe.b_apid)
                    .ok_or_else(|| {
                        ViewerError::InvalidBuffer(format!("Missing channels for {}", recipe.name))
                    })?;
                export::render_rgb(&rgb, width, height)
            }
        })
    }

    fn write(self, image: &LrptImage, dir: &Path) -> Result<Option<Metadata>, ViewerError> {
        let path = dir.join(self.filename());
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|source| ViewerError::Io {
            op: "stage LRPT PNG",
            path: path.clone(),
            source,
        })?;
        self.render(image)?.write_to_png(file.as_file_mut())?;
        let published = file.persist_noclobber(&path).map_err(|e| ViewerError::Io {
            op: "publish LRPT PNG",
            path: path.clone(),
            source: e.error,
        })?;
        // Publication succeeded. If we cannot verify the file, retry the
        // entire set elsewhere, never treat its name as still available.
        Ok(published
            .metadata()
            .map_err(|error| {
                tracing::warn!(?path, ?error, "Cannot verify published LRPT PNG");
            })
            .ok())
    }
}

fn same_object(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn unchanged(path: &Path, saved: &Metadata) -> bool {
    fs::symlink_metadata(path).is_ok_and(|now| {
        now.is_file()
            && same_object(&now, saved)
            && now.len() == saved.len()
            && now.ctime() == saved.ctime()
            && now.ctime_nsec() == saved.ctime_nsec()
            && now.mtime() == saved.mtime()
            && now.mtime_nsec() == saved.mtime_nsec()
    })
}

/// Reserve the whole directory atomically, including when two passes
/// have the same local start time. Never mix in an older pass's files.
fn reserve(base: &Path) -> io::Result<PathBuf> {
    if let Some(parent) = base.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let name = base.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mut candidate = base.to_owned();
    for suffix in 2..=u32::MAX {
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut next = name.to_owned();
                next.push(format!("-{suffix}"));
                candidate = base.with_file_name(next);
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[derive(Clone)]
pub(super) struct Job {
    pub(super) dir: PathBuf,
    image: LrptImage,
    // Keeping the directory open prevents inode reuse after removal.
    reserved: Option<std::sync::Arc<File>>,
    saved: Vec<(Output, Metadata)>,
    missing: Vec<Output>,
}

impl Job {
    pub(super) fn new(dir: PathBuf, image: LrptImage, composites: bool, norad: u32) -> Self {
        let mut ids = image.channel_apids();
        ids.sort_unstable();
        if let Some(sat) = sdr_sat::KNOWN_SATELLITES
            .iter()
            .find(|s| s.norad_id == norad)
        {
            let missing = sat.missing_lrpt_apids(&ids);
            if !missing.is_empty() {
                tracing::warn!(norad, ?missing, ?ids, "LRPT pass missing expected channels");
            }
        }
        let mut missing: Vec<_> = ids.iter().copied().map(Output::Channel).collect();
        if composites {
            for &recipe in COMPOSITE_CATALOG {
                if [recipe.r_apid, recipe.g_apid, recipe.b_apid]
                    .iter()
                    .all(|id| ids.contains(id))
                {
                    missing.push(Output::Composite(recipe));
                }
            }
        }
        Self {
            dir,
            image,
            reserved: None,
            saved: Vec::new(),
            missing,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.missing.len()
    }

    fn intact(&self) -> bool {
        let Some(dir) = &self.reserved else {
            return false;
        };
        let (Ok(original), Ok(now)) = (dir.metadata(), fs::symlink_metadata(&self.dir)) else {
            return false;
        };
        now.is_dir()
            && same_object(&original, &now)
            && self
                .saved
                .iter()
                .all(|(file, meta)| unchanged(&self.dir.join(file.filename()), meta))
    }

    fn restart(&mut self) {
        self.reserved = None;
        self.missing
            .extend(self.saved.drain(..).map(|(file, _)| file));
    }

    fn prepare(&mut self) -> io::Result<()> {
        if self.intact() {
            return Ok(());
        }
        // No longer our folder or one of its files changed. Start a complete
        // set in a fresh directory and leave the old contents untouched.
        self.restart();
        self.dir = reserve(&self.dir)?;
        let dir = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&self.dir)?;
        self.reserved = Some(std::sync::Arc::new(dir));
        Ok(())
    }

    pub(super) fn write(&mut self) -> Result<(), String> {
        self.write_with(Output::write)
    }

    fn write_with(
        &mut self,
        mut publish: impl FnMut(Output, &LrptImage, &Path) -> Result<Option<Metadata>, ViewerError>,
    ) -> Result<(), String> {
        self.prepare().map_err(|e| e.to_string())?;
        // The GTK client is Linux-only. Resolve both staging and publication
        // against the pinned directory even if its pathname is replaced.
        let dir = self.reserved.as_ref().ok_or("Pass directory unavailable")?;
        let pinned = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let mut errors = Vec::new();
        let mut unverified = false;
        self.missing.retain(|&file| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                publish(file, &self.image, &pinned)
            })) {
                Ok(Ok(None)) => {
                    unverified = true;
                    return true;
                }
                Ok(Ok(Some(meta))) => {
                    self.saved.push((file, meta));
                    return false;
                }
                Ok(Err(error)) => {
                    tracing::warn!(?file, ?error, "LRPT PNG save failed");
                    errors.push(format!("{} — {error}", file.filename()));
                }
                Err(_) => errors.push(format!("{} — PNG worker panicked", file.filename())),
            }
            true
        });
        if unverified || !self.intact() {
            self.restart();
            errors.push("Could not verify the complete pass folder after export".to_owned());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(", "))
        }
    }
}

#[cfg(test)]
mod tests;
