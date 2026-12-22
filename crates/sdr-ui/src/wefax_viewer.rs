//! Live WEFAX (radiofax) chart viewer + per-chart PNG export.
//!
//! The live viewer copies new greyscale lines from the shared image.
//! It keeps an ARGB32 surface for GTK and the original greyscale rows
//! for manual PNG exports. The decoder can reset the shared image as
//! soon as it sends a completed chart to the automatic save worker.
//!
//! Three pieces:
//!
//! * [`WefaxImageRenderer`] — pure Cairo renderer. Owns an ARGB32
//!   [`cairo::ImageSurface`] sized for the current chart
//!   ([`sdr_dsp::wefax::PIXELS_PER_LINE`] wide, growing in height as
//!   lines arrive). No GTK dependency, fully unit-testable.
//! * [`WefaxImageView`] — GTK widget wrapping a renderer. Driven by
//!   the `DspToUi::WefaxLineDecoded` handler in
//!   `window/dsp_events.rs`, which requests new rows
//!   on each new line. Cloneable (all state is `Rc`-shared) so
//!   toolbar closures can hold their own handle.
//! * [`open_wefax_viewer_window`] — opens the view in a non-modal
//!   transient window. Header bar: Pause / Resume + Export PNG; the
//!   window-title subtitle reflects the decoder's
//!   [`sdr_dsp::wefax::WefaxState`] phase.
//!
//! [`connect_wefax_action`] wires the `app.wefax-open` action
//! (`Ctrl+Shift+F`). Activating it opens a viewer window and
//! registers the [`WefaxImageHandle`] with the DSP controller via
//! `UiToDsp::SetWefaxImage`.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{cairo, gio, glib};
use libadwaita as adw;

use sdr_dsp::wefax::WefaxState;
use sdr_radio::wefax_image::{WefaxCursor, WefaxImageHandle, WefaxSnapshot};

use crate::viewer::ViewerError;

mod rows;
mod saves;
mod thumbnail;
mod window;

pub(crate) use saves::{ChartSaves, OpenChartError, PublishedChart, SavedCapture};
pub(crate) use thumbnail::Thumbnail;
pub use window::{connect_wefax_action, open_wefax_viewer_if_needed, open_wefax_viewer_window};

// ─── Constants ─────────────────────────────────────────────────────────────

/// Default viewer window size. WEFAX charts are
/// [`sdr_dsp::wefax::PIXELS_PER_LINE`] px wide (1809) and grow
/// arbitrarily tall as lines arrive — well past a typical window's
/// height for a full reception. The drawing area is wrapped in a
/// `GtkScrolledWindow` (see `window::open_wefax_viewer_window`) that
/// grows with the chart and auto-follows the newest line rather than
/// shrinking the whole image to fit.
const VIEWER_WINDOW_WIDTH: i32 = 900;
const VIEWER_WINDOW_HEIGHT: i32 = 700;

/// Background painted before any pixel data arrives, or around the
/// chart when the window's aspect ratio doesn't match the image's.
const BACKGROUND_RGB: [f64; 3] = [0.05, 0.05, 0.06];

/// Subtitle shown before the first `DspToUi::WefaxState` arrives (or
/// after [`WefaxImageView::clear`]).
const WEFAX_VIEWER_PLACEHOLDER_SUBTITLE: &str = "Idle";

/// Pixel tolerance for the "scrolled to bottom" auto-follow check in
/// [`WefaxImageView::follow_scroll_to_bottom`]. Mirrors
/// `sidebar::orbcomm_panel::SCROLL_BOTTOM_TOLERANCE_PX` —
/// `GtkAdjustment` values are fractional, so an exact compare against
/// `upper() - page_size()` would miss sub-pixel rests.
const SCROLL_BOTTOM_TOLERANCE_PX: f64 = 1.0;

// ─── Pure pixel packing ─────────────────────────────────────────────────────

/// Convert up to `width` greyscale samples into Cairo ARGB32 bytes
/// (little-endian BGRA), replicating each grey value across B, G, R
/// and setting A = 0xFF. A `gray` slice shorter than `width` packs
/// the missing columns as black rather than panicking — the same
/// defensive-bounds contract as the RGB copy loop in
/// `sstv_viewer::SstvImageRenderer::update_from_snapshot`.
///
/// Pure and GTK-free — the one function in this module worth unit
/// testing on its own; the GTK widgets around it are smoke-tested.
#[must_use]
pub fn gray_to_argb(gray: &[u8], width: usize) -> Vec<u8> {
    let mut out = vec![0; width * 4];
    pack_gray(gray, &mut out);
    out
}

/// Pack straight into a Cairo row to avoid a temporary ARGB allocation
/// per scan line during display and export.
fn pack_gray(gray: &[u8], out: &mut [u8]) {
    for (column, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let value = gray.get(column).copied().unwrap_or(0);
        *pixel = [value, value, value, 255];
    }
}

// ─── Pure Cairo renderer ────────────────────────────────────────────────────

/// Pure Cairo renderer for a live WEFAX chart.
///
/// The surface grows geometrically. Only the decoded rows are visible,
/// and an ordinary append converts each incoming pixel once.
pub struct WefaxImageRenderer {
    surface: Option<cairo::ImageSurface>,
    width: u32,
    /// Allocated row capacity, including unused rows.
    height: u32,
    lines_written: u32,
    cursor: WefaxCursor,
    /// Most recently received snapshot, cached for PNG export.
    last_snapshot: Option<WefaxSnapshot>,
}

impl Default for WefaxImageRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl WefaxImageRenderer {
    /// Build an empty renderer (no surface allocated yet).
    #[must_use]
    pub fn new() -> Self {
        Self {
            surface: None,
            width: 0,
            height: 0,
            lines_written: 0,
            cursor: WefaxCursor::default(),
            last_snapshot: None,
        }
    }

    /// Reset to empty (ready for a new chart).
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Current painted chart dimensions `(width, rows)` — the size the
    /// wrapping drawing area's content should track. `(0, 0)` before the
    /// first snapshot / after [`Self::clear`]. Uses `lines_written` (rows
    /// actually painted) to match [`Self::render`]'s own height basis;
    /// [`WefaxImageView::set_paused`] reads this to re-sync the canvas to
    /// data accumulated while paused.
    #[must_use]
    pub fn content_dims(&self) -> (u32, u32) {
        (self.width, self.lines_written)
    }

    /// Paint the current surface into `cr`, scaled to fit `(width, height)`
    /// while preserving the chart's aspect ratio. Top-aligned so the
    /// live chart builds downward visually. No-op when no data has
    /// arrived yet.
    ///
    /// # Errors
    ///
    /// Returns [`ViewerError::Cairo`] on any Cairo operation failure.
    #[allow(clippy::cast_precision_loss)]
    pub fn render(&self, cr: &cairo::Context, width: i32, height: i32) -> Result<(), ViewerError> {
        cr.set_source_rgb(BACKGROUND_RGB[0], BACKGROUND_RGB[1], BACKGROUND_RGB[2]);
        cr.paint().map_err(|e| ViewerError::Cairo {
            op: "background paint",
            source: e,
        })?;

        let Some(ref surface) = self.surface else {
            return Ok(());
        };
        if self.lines_written == 0 || width <= 0 || height <= 0 {
            return Ok(());
        }

        let img_w = f64::from(self.width);
        let img_h = f64::from(self.lines_written);
        let scale = (f64::from(width) / img_w).min(f64::from(height) / img_h);
        let off_x = (f64::from(width) - img_w * scale) / 2.0;

        cr.save().map_err(|e| ViewerError::Cairo {
            op: "save",
            source: e,
        })?;
        cr.translate(off_x, 0.0);
        cr.scale(scale, scale);
        cr.set_source_surface(surface, 0.0, 0.0)
            .map_err(|e| ViewerError::Cairo {
                op: "set_source_surface",
                source: e,
            })?;
        cr.rectangle(0.0, 0.0, img_w, img_h);
        cr.fill().map_err(|e| ViewerError::Cairo {
            op: "image fill",
            source: e,
        })?;
        cr.restore().map_err(|e| ViewerError::Cairo {
            op: "restore",
            source: e,
        })?;
        Ok(())
    }

    /// Export the current chart to a PNG file, synchronously.
    ///
    /// **GTK callers must use `gio::spawn_blocking`** to avoid
    /// freezing the main loop during the encode.
    ///
    /// # Errors
    ///
    /// Returns [`ViewerError::EmptyChannel`] when no data has been
    /// received, or a `Cairo` / `Io` / `PngEncode` variant on failure.
    pub fn export_png(&self, path: &Path) -> Result<(), ViewerError> {
        let Some(ref snap) = self.last_snapshot else {
            return Err(ViewerError::EmptyChannel { apid: None });
        };
        if snap.height == 0 {
            return Err(ViewerError::EmptyChannel { apid: None });
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| ViewerError::Io {
                op: "create_dir_all",
                path: parent.to_path_buf(),
                source: e,
            })?;
        }
        write_wefax_gray_png(path, &snap.pixels, snap.width, snap.height)
    }

    /// Clone the latest chart for handing to a
    /// `gio::spawn_blocking` worker.
    #[must_use]
    pub fn snapshot_for_export(&self) -> Option<WefaxSnapshot> {
        self.last_snapshot.clone()
    }
}

/// Write a greyscale WEFAX chart to `path` as a PNG via Cairo.
///
/// This explicit-path API replaces the requested file. The viewer and
/// auto-save use `ChartSaves` to reserve distinct generated filenames.
///
/// # Errors
///
/// Returns [`ViewerError`] on any Cairo, I/O, or PNG encoding failure.
pub fn write_wefax_gray_png(
    path: &Path,
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<(), ViewerError> {
    let surface = gray_surface(pixels, width, height)?;
    let mut file = std::fs::File::create(path).map_err(|source| ViewerError::Io {
        op: "file create",
        path: path.to_path_buf(),
        source,
    })?;
    surface.write_to_png(&mut file)?;
    tracing::info!(?path, width, height, "WEFAX chart exported to PNG");
    Ok(())
}

fn encode_gray_png(
    file: &mut impl std::io::Write,
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<(), ViewerError> {
    gray_surface(pixels, width, height)?.write_to_png(file)?;
    Ok(())
}

fn gray_surface(
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<cairo::ImageSurface, ViewerError> {
    if pixels.is_empty() || width == 0 || height == 0 {
        return Err(ViewerError::EmptyChannel { apid: None });
    }
    if (width as usize).checked_mul(height as usize) != Some(pixels.len()) {
        return Err(ViewerError::InvalidBuffer(
            "WEFAX dimensions do not match the pixels".into(),
        ));
    }
    let mut surface = cairo::ImageSurface::create(
        cairo::Format::ARgb32,
        i32::try_from(width)?,
        i32::try_from(height)?,
    )
    .map_err(|e| ViewerError::Cairo {
        op: "export surface",
        source: e,
    })?;

    let stride = usize::try_from(surface.stride())?;
    {
        let mut data = surface.data()?;
        let w = width as usize;
        for (row, row_pixels) in pixels.chunks_exact(w).enumerate() {
            let row_offset = row * stride;
            pack_gray(row_pixels, &mut data[row_offset..row_offset + w * 4]);
        }
    }
    Ok(surface)
}

/// Map a decoder phase to the short status label shown in the
/// viewer's window-title subtitle.
fn wefax_state_label(state: WefaxState) -> &'static str {
    match state {
        WefaxState::Idle => "Idle",
        WefaxState::Phasing => "Phasing",
        WefaxState::Imaging => "Imaging",
        WefaxState::Stopped => "Stopped",
    }
}

// ─── GTK widget ─────────────────────────────────────────────────────────────

/// Live WEFAX chart viewer widget.
///
/// Holds a `DrawingArea` plus shared rendering state. Cloneable —
/// every clone holds an `Rc` to the same renderer + pause flag, so
/// toolbar callbacks can hold their own handle without lifetime
/// dance. Driven by the `DspToUi::WefaxLineDecoded` handler in
/// `window/dsp_events.rs`, which calls
/// [`WefaxImageView::update_from_handle`] to pull the latest
/// snapshot from the shared [`WefaxImageHandle`] and queue a redraw.
#[derive(Clone)]
pub struct WefaxImageView {
    drawing_area: gtk4::DrawingArea,
    renderer: Rc<RefCell<WefaxImageRenderer>>,
    paused: Rc<Cell<bool>>,
    /// Optional shared-source handle, set via [`Self::set_handle`]
    /// after construction. [`Self::clear`] also clears the
    /// in-flight buffer here so the next [`Self::update_from_handle`]
    /// doesn't replay the rows the user just cleared. Mirrors
    /// `SstvImageView::handle`.
    handle: Rc<RefCell<Option<WefaxImageHandle>>>,
    /// Optional handle to the window's [`adw::WindowTitle`] so
    /// [`Self::set_state_label`] can refresh the subtitle. `None`
    /// for tests / detached views that don't have a window.
    title_widget: Rc<RefCell<Option<adw::WindowTitle>>>,
    /// Vertical `GtkAdjustment` of the wrapping `ScrolledWindow`, set
    /// via [`Self::set_scroll_adjustment`] once
    /// `window::open_wefax_viewer_window` builds it. `None` for tests
    /// / detached views. A WEFAX chart has no fixed height and a long
    /// reception runs well past the window's visible area —
    /// [`Self::update_from_handle`] auto-follows this to the bottom
    /// as new lines arrive, but only when the user was already there
    /// (mirrors `sidebar::orbcomm_panel::OrbcommPanelHandles::append_log_entry`'s
    /// "`was_at_bottom`" + deferred-idle pattern).
    scroll_adjustment: Rc<RefCell<Option<gtk4::Adjustment>>>,
}

impl Default for WefaxImageView {
    fn default() -> Self {
        Self::new()
    }
}

impl WefaxImageView {
    /// Build a fresh view with a blank renderer.
    #[must_use]
    pub fn new() -> Self {
        let renderer = Rc::new(RefCell::new(WefaxImageRenderer::new()));
        let paused = Rc::new(Cell::new(false));

        let drawing_area = gtk4::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .build();
        let renderer_for_draw = Rc::clone(&renderer);
        drawing_area.set_draw_func(move |_area, cr, w, h| {
            if let Err(e) = renderer_for_draw.borrow().render(cr, w, h) {
                tracing::warn!("WEFAX render failed: {e}");
            }
        });

        Self {
            drawing_area,
            renderer,
            paused,
            handle: Rc::new(RefCell::new(None)),
            title_widget: Rc::new(RefCell::new(None)),
            scroll_adjustment: Rc::new(RefCell::new(None)),
        }
    }

    /// Attach a shared [`WefaxImageHandle`] so [`Self::clear`] also
    /// wipes the source-side pixel buffer.
    pub fn set_handle(&self, handle: WefaxImageHandle) {
        *self.handle.borrow_mut() = Some(handle);
    }

    /// Attach the window's [`adw::WindowTitle`] so
    /// [`Self::set_state_label`] can refresh the subtitle.
    /// Idempotent — replaces any previously-attached title.
    pub fn set_title_widget(&self, title: adw::WindowTitle) {
        *self.title_widget.borrow_mut() = Some(title);
    }

    /// Attach the vertical `GtkAdjustment` of the wrapping
    /// `ScrolledWindow` so [`Self::update_from_handle`] can
    /// auto-follow the newest line. Idempotent — replaces any
    /// previously-attached adjustment.
    pub fn set_scroll_adjustment(&self, adjustment: gtk4::Adjustment) {
        *self.scroll_adjustment.borrow_mut() = Some(adjustment);
    }

    /// Update the viewer's window-title subtitle to reflect the
    /// decoder's phase (Idle / Phasing / Imaging / Stopped). No-op
    /// if no title widget has been attached (test / detached views).
    /// Called from `window/dsp_events.rs`'s `DspToUi::WefaxState` arm.
    pub fn set_state_label(&self, state: WefaxState) {
        if let Some(title) = self.title_widget.borrow().as_ref() {
            title.set_subtitle(wefax_state_label(state));
        }
    }

    /// The underlying `GtkDrawingArea`. Pack this into a layout container.
    #[must_use]
    pub fn drawing_area(&self) -> &gtk4::DrawingArea {
        &self.drawing_area
    }

    /// Pull the latest snapshot from `handle` and update the renderer.
    /// Queues a redraw only if the surface was repainted and the
    /// viewer is not paused. Always buffers data even when paused so
    /// nothing is lost while the user inspects the chart.
    pub fn update_from_handle(&self, handle: &WefaxImageHandle) {
        self.refresh(|renderer| renderer.update_from_handle(handle));
    }

    pub(crate) fn finish_chart(&self, chart: &WefaxSnapshot) {
        self.refresh(|renderer| renderer.update_full(std::borrow::Cow::Borrowed(chart)));
    }

    fn refresh(&self, update: impl FnOnce(&mut WefaxImageRenderer) -> bool) {
        let (width, height) = {
            let mut renderer = self.renderer.borrow_mut();
            if !update(&mut renderer) {
                return;
            }
            renderer.content_dims()
        };
        // While paused, the renderer keeps accumulating (above) but the
        // visible canvas stays frozen — `set_paused` re-syncs it on
        // resume. The size-growth MUST stay inside this gate: growing a
        // `DrawingArea`'s content size forces GTK to repaint the surface
        // even without an explicit `queue_draw`, so mutating it while
        // paused defeats Pause (the regression fixed here — it used to
        // run unconditionally before the gate).
        if self.paused.get() {
            return;
        }
        self.apply_to_canvas(width, height);
    }

    /// Grow the drawing area to the chart's current pixel size, queue a
    /// repaint, and auto-follow to the newest line. The single choke
    /// point for every visible-canvas mutation, so the `paused` gate has
    /// one place to guard. A WEFAX chart has no fixed height and easily
    /// outgrows the window over a full reception; `render()` still
    /// scale-fits defensively, but with the allocation tracking the
    /// surface 1:1 the chart paints at native resolution rather than
    /// shrinking away.
    fn apply_to_canvas(&self, width: u32, height: u32) {
        self.drawing_area
            .set_content_width(i32::try_from(width).unwrap_or(i32::MAX));
        self.drawing_area
            .set_content_height(i32::try_from(height).unwrap_or(i32::MAX));
        self.drawing_area.queue_draw();
        self.follow_scroll_to_bottom();
    }

    /// Auto-scroll the wrapping `ScrolledWindow` to the newest line,
    /// but only when the user was already scrolled to the bottom —
    /// mirrors
    /// `sidebar::orbcomm_panel::OrbcommPanelHandles::append_log_entry`'s
    /// "`was_at_bottom`" + deferred-idle pattern. The scroll is
    /// deferred to the next main-loop idle because `GtkScrolledWindow`
    /// recomputes its adjustment bounds on the next size-allocate
    /// pass, not synchronously inside `set_content_height`. No-op if
    /// no adjustment has been attached (test / detached views, or a
    /// viewer window not yet built).
    fn follow_scroll_to_bottom(&self) {
        let Some(adj) = self.scroll_adjustment.borrow().clone() else {
            return;
        };
        let was_at_bottom = (adj.value() + adj.page_size() - adj.upper()).abs()
            < SCROLL_BOTTOM_TOLERANCE_PX
            || adj.upper() <= adj.page_size();
        if !was_at_bottom {
            return;
        }
        let adj_weak = adj.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(adj) = adj_weak.upgrade() {
                adj.set_value(adj.upper());
            }
        });
    }

    /// Wipe all buffered data and queue a redraw. Also clears the
    /// shared [`WefaxImageHandle`] (if attached via
    /// [`Self::set_handle`]) so the next [`Self::update_from_handle`]
    /// doesn't replay the rows we just cleared. Resets the
    /// window-title subtitle to "Idle" and collapses the drawing
    /// area's content size + scroll position back to the top so a
    /// new chart starts fresh rather than leaving the old chart's
    /// scrollbar / position behind.
    pub fn clear(&self) {
        if let Some(handle) = self.handle.borrow().as_ref() {
            handle.clear();
        }
        self.renderer.borrow_mut().clear();
        self.drawing_area.set_content_width(0);
        self.drawing_area.set_content_height(0);
        if let Some(adj) = self.scroll_adjustment.borrow().as_ref() {
            adj.set_value(0.0);
        }
        self.drawing_area.queue_draw();
        self.set_state_label(WefaxState::Idle);
    }

    /// Toggle pause / resume. Pausing freezes the visible canvas;
    /// snapshots pushed while paused still accumulate so nothing is
    /// lost, and become visible on resume via a forced single redraw.
    pub fn set_paused(&self, paused: bool) {
        let was_paused = self.paused.replace(paused);
        if was_paused && !paused {
            // Resume: the canvas was frozen at its pre-pause size while
            // updates accumulated in the renderer. Re-sync the drawing
            // area to the renderer's current dimensions (grown while
            // paused) and repaint, so the accumulated lines become
            // visible instead of being clipped to the stale content size.
            let (width, height) = self.renderer.borrow().content_dims();
            self.apply_to_canvas(width, height);
        }
    }

    /// `true` when the view is currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.get()
    }

    /// Asynchronously export the current chart to PNG.
    ///
    /// Snapshots the pixel data on the GTK main thread,
    /// spawns a `gio::spawn_blocking` worker for the CPU-heavy encode,
    /// then marshals the result back to the main context where
    /// `on_complete` fires. Mirrors
    /// [`crate::sstv_viewer::SstvImageView::export_png_async`].
    pub fn export_png_async(
        &self,
        path: PathBuf,
        on_complete: impl FnOnce(Result<(), ViewerError>) + 'static,
    ) {
        let snap = self.renderer.borrow().snapshot_for_export();
        let Some(snap) = snap else {
            on_complete(Err(ViewerError::EmptyChannel { apid: None }));
            return;
        };
        if snap.height == 0 {
            on_complete(Err(ViewerError::EmptyChannel { apid: None }));
            return;
        }
        glib::spawn_future_local(async move {
            let join = gio::spawn_blocking(move || {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent).map_err(|e| ViewerError::Io {
                        op: "create_dir_all",
                        path: parent.to_path_buf(),
                        source: e,
                    })?;
                }
                write_wefax_gray_png(&path, &snap.pixels, snap.width, snap.height)
            })
            .await;
            let result = match join {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("WEFAX PNG export worker panicked: {e:?}");
                    Err(ViewerError::InvalidBuffer(
                        "PNG export worker panicked — see logs".to_string(),
                    ))
                }
            };
            on_complete(result);
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
