//! Only the detached pass crosses into the worker. Build composites one
//! at a time and keep only the missing output names for a retry.

use super::super::{COMPOSITE_CATALOG, CompositeRecipe, export};
use crate::viewer::ViewerError;
use sdr_lrpt::image::IMAGE_WIDTH;
use sdr_radio::lrpt_image::LrptImage;
use std::io;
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

    fn write(self, image: &LrptImage, dir: &Path) -> Result<(), ViewerError> {
        let path = dir.join(self.filename());
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|source| ViewerError::Io {
            op: "stage LRPT PNG",
            path: path.clone(),
            source,
        })?;
        self.render(image)?.write_to_png(file.as_file_mut())?;
        file.persist_noclobber(&path).map_err(|e| ViewerError::Io {
            op: "publish LRPT PNG",
            path,
            source: e.error,
        })?;
        Ok(())
    }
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
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && candidate.is_dir() => {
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
    reserved: bool,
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
            reserved: false,
            missing,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.missing.len()
    }

    pub(super) fn write(&mut self) -> Result<(), String> {
        if self.reserved {
            std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        } else {
            self.dir = reserve(&self.dir).map_err(|e| e.to_string())?;
            self.reserved = true;
        }
        let mut errors = Vec::new();
        self.missing.retain(|&file| {
            if let Err(error) = file.write(&self.image, &self.dir) {
                tracing::warn!(?file, ?error, "LRPT PNG save failed");
                errors.push(format!("{} — {error}", file.filename()));
                return true;
            }
            false
        });
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(", "))
        }
    }
}

#[cfg(test)]
mod tests;
