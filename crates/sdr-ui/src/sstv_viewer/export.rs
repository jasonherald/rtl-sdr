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

#[cfg(test)]
mod tests {
    use super::*;
    use gtk4::cairo::{Format, ImageSurface};

    #[test]
    fn partial_snapshot_preserves_received_rgb_and_leaves_unwritten_rows_transparent() {
        let (_dir, path) = crate::test_util::test_output_path("partial.png");
        let snapshot = SstvSnapshot {
            width: 2,
            height: 4,
            lines_written: 2,
            pixels: vec![[12, 34, 56], [0, 0, 0], [211, 123, 77], [7, 189, 255]],
        };
        write_snapshot(&path, &snapshot).expect("export partial SSTV image");

        let mut file = std::fs::File::open(path).expect("open exported PNG");
        let mut png = ImageSurface::create_from_png(&mut file).expect("decode exported PNG");
        assert_eq!((png.width(), png.height()), (2, 4));
        assert_eq!(png.format(), Format::ARgb32);
        let stride = usize::try_from(png.stride()).expect("positive stride");
        let data = png.data().expect("decoded pixels");
        for (y, row) in data.chunks_exact(stride).enumerate() {
            for x in 0..2 {
                // Cairo stores ARGB32 as native-endian words. Even a received
                // black pixel must be opaque, unlike the missing rows.
                let expected = snapshot
                    .pixels
                    .get(y * 2 + x)
                    .map_or(0, |&[r, g, b]| u32::from_be_bytes([255, r, g, b]));
                assert_eq!(
                    &row[x * 4..x * 4 + 4],
                    &expected.to_ne_bytes(),
                    "pixel ({x}, {y})"
                );
            }
        }
    }
}
