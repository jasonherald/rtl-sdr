//! PNG encoding shared by manual SSTV exports and automatic pass saves.

use std::path::Path;

use sdr_lrpt::image::{PngExportError, PngImage};
use sdr_radio::sstv_image::SstvSnapshot;

use crate::viewer::{ViewerError, save_png};

/// A live snapshot contains only the rows received so far. Keep the full
/// canvas height and leave the remaining rows transparent for manual export.
pub(super) fn write_snapshot(path: &Path, snap: &SstvSnapshot) -> Result<(), ViewerError> {
    if snap.lines_written == snap.height {
        return write_sstv_rgb_png(path, &snap.pixels, snap.width, snap.height);
    }
    let width = snap.width as usize;
    let height = snap.height as usize;
    let rows = snap.lines_written as usize;
    if rows > height || width.checked_mul(rows) != Some(snap.pixels.len()) {
        return Err(PngExportError::BufferSizeMismatch.into());
    }
    if snap.pixels.is_empty() {
        return Err(ViewerError::EmptyChannel { apid: None });
    }
    if i32::try_from(height).is_err() {
        return Err(ViewerError::DimensionTooLarge {
            dim: "height",
            value: height,
        });
    }
    let count = width
        .checked_mul(height)
        .ok_or(ViewerError::DimensionTooLarge {
            dim: "width × height",
            value: usize::MAX,
        })?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(count)
        .map_err(|_| ViewerError::DimensionTooLarge {
            dim: "RGBA pixel count",
            value: count,
        })?;
    rgba.extend(snap.pixels.iter().map(|&[r, g, b]| [r, g, b, 255]));
    rgba.resize(count, [0; 4]);
    save_png(path, &PngImage::rgba(width, height, rgba.as_flattened())?)
}

/// Write a full SSTV frame, including the pass buffer's black padding.
///
/// # Errors
/// Returns [`ViewerError`] for empty or malformed frames and output errors.
pub fn write_sstv_rgb_png(
    path: &Path,
    pixels: &[[u8; 3]],
    width: u32,
    height: u32,
) -> Result<(), ViewerError> {
    if pixels.is_empty() || width == 0 || height == 0 {
        return Err(ViewerError::EmptyChannel { apid: None });
    }
    let image = PngImage::rgb(width as usize, height as usize, pixels.as_flattened())?;
    save_png(path, &image)?;
    tracing::info!(?path, width, height, "SSTV image exported to PNG");
    Ok(())
}
