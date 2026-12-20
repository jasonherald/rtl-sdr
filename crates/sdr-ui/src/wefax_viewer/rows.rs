//! Incremental rendering for a growing WEFAX chart.

use super::{
    ViewerError, WefaxCursor, WefaxImageHandle, WefaxImageRenderer, WefaxSnapshot, cairo,
    gray_surface,
};
use sdr_radio::wefax_image::MAX_WEFAX_LINES;
use std::borrow::Cow;

impl WefaxImageRenderer {
    /// Apply a complete standalone snapshot. The live view uses the
    /// handle's cursor so it never has to compare the old prefix.
    pub fn update_from_snapshot(&mut self, snap: WefaxSnapshot) -> bool {
        self.update_full(Cow::Owned(snap))
    }

    /// A completion is borrowed from the auto-save path. When GTK was
    /// behind, copy only the missing rows into the viewer's export buffer.
    pub(super) fn update_full(&mut self, snap: Cow<'_, WefaxSnapshot>) -> bool {
        self.cursor = WefaxCursor::default();
        if let Some(previous) = &self.last_snapshot
            && previous.width == snap.width
            && snap.height >= previous.height
            && snap.pixels.starts_with(&previous.pixels)
        {
            if snap.height == previous.height {
                return false;
            }
            let rows = WefaxSnapshot {
                width: snap.width,
                height: snap.height - previous.height,
                pixels: snap.pixels[previous.pixels.len()..].to_vec(),
            };
            return self.apply_rows(previous.height, rows);
        }
        self.apply_rows(0, snap.into_owned())
    }

    pub(super) fn update_from_handle(&mut self, handle: &WefaxImageHandle) -> bool {
        let Some((first, rows)) = handle.rows_since(&mut self.cursor) else {
            return false;
        };
        self.apply_rows(first, rows)
    }

    fn apply_rows(&mut self, first: u32, rows: WefaxSnapshot) -> bool {
        if let Err(error) = self.paint_rows(first, &rows) {
            // If Cairo refused a paint, request the full chart next time.
            self.cursor = WefaxCursor::default();
            tracing::warn!(%error, "WEFAX live chart update failed");
            return false;
        }
        self.width = rows.width;
        self.lines_written = first + rows.height;
        if let Some(chart) = self.last_snapshot.as_mut().filter(|_| first != 0) {
            chart.pixels.extend(rows.pixels);
            chart.height = self.lines_written;
        } else {
            self.last_snapshot = Some(rows);
        }
        true
    }

    fn paint_rows(&mut self, first: u32, rows: &WefaxSnapshot) -> Result<(), ViewerError> {
        let height = first
            .checked_add(rows.height)
            .filter(|h| *h <= MAX_WEFAX_LINES)
            .ok_or_else(|| {
                ViewerError::InvalidBuffer("WEFAX chart exceeds the line limit".into())
            })?;
        let stripe = gray_surface(&rows.pixels, rows.width, rows.height)?;
        if let Some(surface) = &self.surface
            && first > 0
            && height <= self.height
        {
            return paint(surface, &stripe, first);
        }
        // A reset always starts a fresh surface, even when the new
        // chart has exactly the same dimensions as its predecessor.
        let capacity = height.next_power_of_two().min(MAX_WEFAX_LINES);
        let surface = cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            i32::try_from(rows.width)?,
            i32::try_from(capacity)?,
        )
        .map_err(|source| ViewerError::Cairo {
            op: "grow WEFAX chart",
            source,
        })?;
        if let Some(previous) = &self.surface
            && first > 0
        {
            paint(&surface, previous, 0)?;
        }
        paint(&surface, &stripe, first)?;
        self.surface = Some(surface);
        self.height = capacity;
        Ok(())
    }
}

/// GTK may retain a reference to the surface from the previous draw.
/// Paint through Cairo so appending rows does not need exclusive access
/// to the backing memory. The clip bounds work to the incoming stripe.
fn paint(
    target: &cairo::ImageSurface,
    stripe: &cairo::ImageSurface,
    first: u32,
) -> Result<(), ViewerError> {
    let fail = |source| ViewerError::Cairo {
        op: "paint WEFAX rows",
        source,
    };
    let cr = cairo::Context::new(target).map_err(fail)?;
    let y = f64::from(first);
    cr.set_source_surface(stripe, 0.0, y).map_err(fail)?;
    cr.rectangle(
        0.0,
        y,
        f64::from(stripe.width()),
        f64::from(stripe.height()),
    );
    cr.fill().map_err(fail)
}
