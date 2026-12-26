//! Only the detached pass crosses into the worker. Build composites one
//! at a time and keep only the missing output names for a retry.

use super::super::{COMPOSITE_CATALOG, CompositeRecipe};
use crate::viewer::ViewerError;
use rustix::fs::{
    AtFlags, CWD, Mode, OFlags, RenameFlags, linkat, openat, renameat_with, unlinkat,
};
use sdr_lrpt::image::{IMAGE_WIDTH, PngImage};
use sdr_radio::lrpt_image::LrptImage;
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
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

    fn encode(self, image: &LrptImage, file: &mut File) -> Result<(), ViewerError> {
        // Keep disk I/O outside the assembler lock. A stage is published
        // only after the encoder has written and flushed the whole file.
        match self {
            Self::Channel(id) => {
                let channel = image
                    .with_assembler(|a| a.channel(id).cloned())
                    .ok_or_else(|| ViewerError::InvalidBuffer(format!("Missing APID {id}")))?;
                PngImage::greyscale(IMAGE_WIDTH, channel.lines, &channel.pixels)?.write_to(file)?;
            }
            Self::Composite(recipe) => {
                let (width, height, rgb) = image
                    .with_assembler(|a| {
                        a.composite_rgb(recipe.r_apid, recipe.g_apid, recipe.b_apid)
                    })
                    .ok_or_else(|| {
                        ViewerError::InvalidBuffer(format!("Missing channels for {}", recipe.name))
                    })?;
                PngImage::rgb(width, height, &rgb)?.write_to(file)?;
            }
        }
        Ok(())
    }

    fn write(self, image: &LrptImage, dir: &Destination) -> Result<Option<Metadata>, ViewerError> {
        let name = self.filename();
        let path = dir.path.join(&name);
        // Both names are relative to the same private directory. A retry
        // in an intact folder needs no write access to its parent.
        let mut stage =
            StagedPng::create(&dir.handle, &name).map_err(|source| ViewerError::Io {
                op: "stage LRPT PNG",
                path: path.clone(),
                source,
            })?;
        self.encode(image, &mut stage.file)?;
        stage.publish(&name).map_err(|source| ViewerError::Io {
            op: "publish LRPT PNG",
            path: path.clone(),
            source,
        })?;
        // Publication succeeded. If we cannot verify the file, retry the
        // entire set elsewhere, never treat its name as still available.
        Ok(stage
            .file
            .metadata()
            .map_err(|error| {
                tracing::warn!(?path, ?error, "Cannot verify published LRPT PNG");
            })
            .ok())
    }
}

/// Keep cleanup relative to the held directory even on encoder failure
/// or unwind. Only a staging file we created is eligible for removal.
struct StagedPng<'a> {
    dir: &'a File,
    name: String,
    file: File,
    published: bool,
}

impl<'a> StagedPng<'a> {
    fn create(dir: &'a File, output: &str) -> io::Result<Self> {
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
        for suffix in 0..u32::MAX {
            let name = format!(".{output}.{suffix}.part");
            match openat(dir, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => {
                    return Ok(Self {
                        dir,
                        name,
                        file: fd.into(),
                        published: false,
                    });
                }
                Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn publish(&mut self, name: &str) -> io::Result<()> {
        let result = renameat_with(
            self.dir,
            self.name.as_str(),
            self.dir,
            name,
            RenameFlags::NOREPLACE,
        );
        self.finish_publish(name, result)
    }

    fn finish_publish(&mut self, name: &str, result: rustix::io::Result<()>) -> io::Result<()> {
        if result == Err(rustix::io::Errno::INVAL) {
            // This filesystem rejects RENAME_NOREPLACE. Linking the finished
            // PNG is atomic and fails if the destination already exists.
            linkat(
                self.dir,
                self.name.as_str(),
                self.dir,
                name,
                AtFlags::empty(),
            )?;
            // Remove the staging link before capturing ctime for retry checks.
            // The final file is already published even if cleanup fails.
            if let Err(error) = unlinkat(self.dir, self.name.as_str(), AtFlags::empty()) {
                tracing::warn!(?error, name, "Could not remove LRPT staging link");
            }
        } else {
            result?;
        }
        self.published = true;
        Ok(())
    }
}

impl Drop for StagedPng<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = unlinkat(self.dir, self.name.as_str(), AtFlags::empty());
        }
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

struct Destination {
    path: PathBuf,
    handle: File,
}

/// Open a private staging directory *before* it acquires the predictable
/// pass name. Publish that same directory atomically, skipping collisions.
fn reserve(base: &Path) -> io::Result<Destination> {
    reserve_with(base, |from, to| {
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)
    })
}

fn reserve_with(
    base: &Path,
    mut rename: impl FnMut(&Path, &Path) -> rustix::io::Result<()>,
) -> io::Result<Destination> {
    let parent = base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = base.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    // The unique name also serves as the final pass directory when the
    // filesystem cannot perform a no-replace rename.
    let mut prefix = name.to_owned();
    prefix.push("-");
    let staged = tempfile::Builder::new()
        .prefix(&prefix)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let handle = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(staged.path())?;
    let mut path = base.to_owned();
    for suffix in 2..=u32::MAX {
        match rename(staged.path(), &path) {
            Ok(()) => {
                let _ = staged.keep();
            }
            Err(rustix::io::Errno::INVAL) => path = staged.keep(),
            Err(rustix::io::Errno::EXIST) => {
                let mut next = name.to_owned();
                next.push(format!("-{suffix}"));
                path = base.with_file_name(next);
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        let now = fs::symlink_metadata(&path)?;
        if !now.is_dir() || !same_object(&now, &handle.metadata()?) {
            return Err(io::Error::other(
                "LRPT pass directory changed during reservation",
            ));
        }
        return Ok(Destination { path, handle });
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[derive(Clone)]
pub(super) struct Job {
    pub(super) dir: PathBuf,
    image: LrptImage,
    // Keeping the directory open prevents inode reuse after removal.
    reserved: Option<std::sync::Arc<Destination>>,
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

    /// Sum APID rows once. Composites count as additional files only.
    pub(super) fn outcome_counts(&self) -> (usize, usize) {
        let lines = self
            .image
            .with_assembler(|a| a.channels().map(|(_, c)| c.lines).sum());
        (lines, self.saved.len())
    }

    fn intact(&self) -> bool {
        let Some(dir) = &self.reserved else {
            return false;
        };
        let (Ok(original), Ok(now)) = (dir.handle.metadata(), fs::symlink_metadata(&self.dir))
        else {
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
        let dir = reserve(&self.dir)?;
        self.dir.clone_from(&dir.path);
        self.reserved = Some(std::sync::Arc::new(dir));
        Ok(())
    }

    pub(super) fn write(&mut self) -> Result<(), String> {
        self.write_with(Output::write)
    }

    fn write_with(
        &mut self,
        mut publish: impl FnMut(
            Output,
            &LrptImage,
            &Destination,
        ) -> Result<Option<Metadata>, ViewerError>,
    ) -> Result<(), String> {
        self.prepare().map_err(|e| e.to_string())?;
        let dir = self.reserved.as_ref().ok_or("Pass directory unavailable")?;
        let mut errors = Vec::new();
        let mut unverified = false;
        self.missing.retain(|&file| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                publish(file, &self.image, dir)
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
