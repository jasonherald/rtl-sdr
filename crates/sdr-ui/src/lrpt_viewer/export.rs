//! The LRPT viewer hands an owned [`ExportSnapshot`] to its PNG worker.
//! Manual exports and staged pass saves share the checked [`PngImage`]
//! encoder. The viewer chooses the path for each manual export.

use std::path::{Path, PathBuf};

use gtk4::glib;

use super::composite::CompositeRecipe;
use crate::viewer::{ViewerError, save_png};
use sdr_lrpt::image::PngImage;

// ─── Standalone PNG writer ─────────────────────────────────────────────

/// Write one intensity byte per pixel in row-major order.
///
/// # Errors
/// Returns [`ViewerError`] if the geometry or byte count is invalid,
/// the destination cannot be created or the PNG cannot be encoded.
pub fn write_greyscale_png(
    path: &Path,
    pixels: &[u8],
    width: usize,
    height: usize,
) -> Result<(), ViewerError> {
    save_png(path, &PngImage::greyscale(width, height, pixels)?)
}

/// Write interleaved RGB pixels in row-major order.
///
/// # Errors
/// Returns [`ViewerError`] if the geometry or byte count is invalid,
/// the destination cannot be created or the PNG cannot be encoded.
pub fn write_rgb_png(
    path: &Path,
    pixels: &[u8],
    width: usize,
    height: usize,
) -> Result<(), ViewerError> {
    save_png(path, &PngImage::rgb(width, height, pixels)?)
}

/// Tagged snapshot returned by [`super::LrptImageView::snapshot_for_export`]
/// — what the worker thread needs to write the PNG that matches
/// the viewer's current on-screen state.
///
/// The two variants split per-APID greyscale exports from
/// composite RGB exports because each path has its own writer
/// (`write_greyscale_png` vs the assemble-then-`write_rgb_png`
/// pair). Without the variant tag the export button would have to
/// reach back into the renderer from the worker, which would race
/// the live drain tick. Per CR round 2 on PR #575.
#[derive(Debug)]
pub enum ExportSnapshot {
    /// Single per-APID greyscale channel — the previous-only
    /// path, kept for the no-composite case.
    Channel {
        /// AVHRR channel ID.
        apid: u16,
        /// Cloned per-channel pixel buffer + line count.
        buffer: sdr_lrpt::image::ChannelBuffer,
    },
    /// Three-channel RGB composite. The worker calls
    /// [`sdr_lrpt::image::assemble_rgb_composite`] on the snapshot
    /// to interleave R/G/B bytes, then [`write_rgb_png`] to write
    /// the file. Both calls run inside `gio::spawn_blocking` so
    /// the GTK main loop isn't blocked on either the per-pixel
    /// walk or the PNG encode.
    Composite {
        /// Recipe identifying which AVHRR channels are R/G/B.
        recipe: CompositeRecipe,
        /// Cloned source-channel pixels + truncated height.
        snapshot: sdr_lrpt::image::CompositeSnapshot,
    },
}

impl ExportSnapshot {
    /// Encode exactly the source rows captured under the assembler lock.
    pub(super) fn write_png(self, path: &Path) -> Result<(), ViewerError> {
        use sdr_lrpt::image::{IMAGE_WIDTH, assemble_rgb_composite};

        match self {
            Self::Channel { buffer, .. } => {
                write_greyscale_png(path, &buffer.pixels, IMAGE_WIDTH, buffer.lines)
            }
            Self::Composite { snapshot, .. } => {
                let rgb = assemble_rgb_composite(
                    &snapshot.r_pixels,
                    &snapshot.g_pixels,
                    &snapshot.b_pixels,
                    snapshot.height,
                );
                write_rgb_png(path, &rgb, IMAGE_WIDTH, snapshot.height)
            }
        }
    }
}

/// `YYYY-MM-DD-HHMMSS-uuuuuu` local timestamp, or `"unknown"` when
/// glib can't resolve the local clock. Shared by both export-path
/// builders below so the manual (per-APID) and composite filename
/// conventions can't drift apart — they must keep sorting together
/// in `~/sdr-recordings`. The microsecond suffix prevents
/// same-second overwrite collisions (per `CodeRabbit` round 13 on
/// PR #543; deduplicated per CR round 1 on PR #883).
fn export_timestamp() -> String {
    glib::DateTime::now_local()
        .as_ref()
        .ok()
        .and_then(|dt| {
            let stamp = dt.format("%Y-%m-%d-%H%M%S").ok()?;
            // glib's `microsecond()` is 0..=999_999, zero-padded
            // to 6 digits keeps lexical-sort matching wall-clock.
            Some(format!("{stamp}-{usec:06}", usec = dt.microsecond()))
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// Default path the Export PNG button writes to:
/// `~/sdr-recordings/lrpt-{apid}-YYYY-MM-DD-HHMMSS-uuuuuu.png`.
///
/// The microsecond suffix prevents collisions when the user
/// rapid-fires the export button on the same channel within the
/// same second — without it, the second export silently
/// overwrote the first via `File::create`'s truncate semantics.
/// Per `CodeRabbit` round 13 on PR #543.
pub(super) fn default_export_path(apid: Option<u16>) -> PathBuf {
    let timestamp = export_timestamp();
    let apid_part = apid.map_or_else(|| "unknown".to_string(), |a| format!("apid{a}"));
    crate::user_dirs::home()
        .join("sdr-recordings")
        .join(format!("lrpt-{apid_part}-{timestamp}.png"))
}

/// Default path the composite-mode Export PNG button writes to:
/// `~/sdr-recordings/lrpt-composite-{slug}-YYYY-MM-DD-HHMMSS-uuuuuu.png`.
///
/// Same microsecond-suffix collision protection as
/// [`default_export_path`]. The recipe `name` is sanitized via
/// the same slug rules used for the LOS-side composite filenames
/// in `window.rs::SaveLrptPass` so the manual and auto-record
/// paths share a disk-layout convention. Per CR round 2 on PR
/// #575.
pub(super) fn composite_export_path(recipe_name: &str) -> PathBuf {
    let timestamp = export_timestamp();
    let slug = recipe_name.replace(' ', "-").replace(['/', '\\'], "_");
    crate::user_dirs::home()
        .join("sdr-recordings")
        .join(format!("lrpt-composite-{slug}-{timestamp}.png"))
}
