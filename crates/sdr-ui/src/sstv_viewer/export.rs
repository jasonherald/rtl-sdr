//! PNG encoding shared by manual SSTV exports and automatic pass saves.

use std::path::Path;

use gtk4::cairo;
use sdr_radio::sstv_image::SstvSnapshot;

use crate::viewer::ViewerError;

/// Manual exports may target a new directory before a recorder has run.
pub(super) fn write_snapshot(path: &Path, snap: &SstvSnapshot) -> Result<(), ViewerError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| ViewerError::Io {
            op: "create_dir_all",
            path: parent.to_path_buf(),
            source,
        })?;
    }
    write_sstv_rgb_png(path, &snap.pixels, snap.width, snap.height)
}

/// Write an RGB SSTV image to `path` as a PNG via Cairo.
///
/// Mirrors [`crate::lrpt_viewer::write_rgb_png`] but works with the
/// SSTV `Vec<[u8; 3]>` format directly. `Cairo` objects are `!Send`
/// but we only create and use them within this function, so calling
/// it from a `gio::spawn_blocking` worker is safe.
///
/// # Errors
///
/// Returns [`ViewerError`] on any Cairo, I/O, or PNG encoding failure.
#[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
pub fn write_sstv_rgb_png(
    path: &Path,
    pixels: &[[u8; 3]],
    width: u32,
    height: u32,
) -> Result<(), ViewerError> {
    if pixels.is_empty() || width == 0 || height == 0 {
        return Err(ViewerError::EmptyChannel { apid: None });
    }
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, width as i32, height as i32).map_err(
            |e| ViewerError::Cairo {
                op: "export surface",
                source: e,
            },
        )?;

    let stride = usize::try_from(surface.stride())?;
    {
        let mut data = surface.data()?;
        let w = width as usize;
        for (row, row_pixels) in pixels.chunks_exact(w).enumerate() {
            let row_offset = row * stride;
            for (col, &[r, g, b]) in row_pixels.iter().enumerate() {
                let p = row_offset + col * 4;
                if p + 3 < data.len() {
                    data[p] = b;
                    data[p + 1] = g;
                    data[p + 2] = r;
                    data[p + 3] = 0xFF;
                }
            }
        }
    }
    let mut file = std::fs::File::create(path).map_err(|e| ViewerError::Io {
        op: "file create",
        path: path.to_path_buf(),
        source: e,
    })?;
    surface.write_to_png(&mut file)?;
    tracing::info!(?path, width, height, "SSTV image exported to PNG");
    Ok(())
}
