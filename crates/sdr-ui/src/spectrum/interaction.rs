//! Pointer interaction for the spectrum display (issue #819):
//! click-to-tune (VFO and scanner-locked absolute variants),
//! VFO passband / bandwidth-handle drag, and scroll-to-zoom.
//! Split out of `spectrum/mod.rs` per the file-size pass; the
//! gesture installers take the [`SpectrumShared`] bundle (per the
//! 8-parameter gate, PR #880 deps-struct precedent) and each
//! signal's body lives in its own handler function per the
//! 50-NLOC gate.

use std::cell::Cell;
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;

use super::ZOOMED_IN_SPAN_RATIO_THRESHOLD;
use super::build::SpectrumShared;
use super::vfo_overlay::{BwHandle, HitZone, VfoState};
use crate::messages::UiToDsp;

/// Attach a click-to-tune gesture to a `DrawingArea`.
///
/// Single-clicking sets the VFO center to the clicked frequency.
pub(super) fn attach_click_gesture(
    area: &gtk4::DrawingArea,
    shared: &Rc<SpectrumShared>,
    dsp_tx: std::sync::mpsc::Sender<UiToDsp>,
) {
    let click = gtk4::GestureClick::new();
    let shared = Rc::clone(shared);
    let area_weak = area.downgrade();
    click.connect_pressed(move |_gesture, _n_press, x, _y| {
        let Some(area) = area_weak.upgrade() else {
            return;
        };
        on_spectrum_click(&area, &shared, &dsp_tx, x);
    });
    area.add_controller(click);
}

/// Body of the click-to-tune press handler. Split out of
/// [`attach_click_gesture`] per the 50-NLOC gate (#819).
fn on_spectrum_click(
    area: &gtk4::DrawingArea,
    shared: &SpectrumShared,
    dsp_tx: &std::sync::mpsc::Sender<UiToDsp>,
    x: f64,
) {
    if shared.selection.select.is_active() {
        return;
    }
    let width = f64::from(area.width());

    // Scanner-locked path: the X axis represents an
    // absolute multi-channel range, not a centre-relative
    // VFO. A click here means "I see something interesting,
    // jump to it" — which only makes sense after force-
    // disabling the scanner so the radio actually parks on
    // the chosen frequency. The wiring layer's callback
    // handles both: flips the master switch off (which
    // tears down the lock via `connect_active_notify`)
    // and dispatches `UiToDsp::Tune { .. }`. Skip
    // the regular SetVfoOffset path entirely — it'd dispatch
    // a centre-relative offset against a wandering active-
    // channel centre, which is meaningless. Per issue #563.
    let lock_snapshot = *shared.scanner_axis_lock.borrow();
    if let Some(lock) = lock_snapshot {
        locked_click_to_tune(area, shared, &lock, x, width);
        return;
    }

    let mut vfo = shared.vfo_state.borrow_mut();
    let hz = vfo.pixel_to_hz(x, width);
    // Snapshot display span + max span BEFORE mutating offset so
    // a post-investigation diff of the trace can tell (a) whether
    // the click landed inside the AA-filter-safe subset of the
    // display, and (b) whether the user was zoomed in — zoom
    // modifies `display_start_hz` / `display_end_hz` at runtime
    // so a fixed ±bandwidth/2 assumption doesn't hold. Per #337
    // investigation in PR batch with #407 / #157 / #400.
    let display_start_hz = vfo.display_start_hz;
    let display_end_hz = vfo.display_end_hz;
    let max_span_hz = vfo.max_span_hz;
    vfo.offset_hz = hz;
    let offset = vfo.offset_hz;
    tracing::debug!(
        click_x = x,
        width,
        display_start_hz,
        display_end_hz,
        max_span_hz,
        zoomed_in =
            (display_end_hz - display_start_hz) < max_span_hz * ZOOMED_IN_SPAN_RATIO_THRESHOLD,
        offset_hz = offset,
        "click-to-tune: computed offset from pixel"
    );
    drop(vfo);

    send_vfo_gesture(&shared.vfo_offset_callback, dsp_tx, offset, None);
    area.queue_draw();
}

/// Only a queued offset will have a receiver reply. Notify GTK after
/// releasing the overlay borrow and successfully sending the offset.
fn send_vfo_gesture(
    callback: &super::VfoOffsetCallback,
    dsp_tx: &std::sync::mpsc::Sender<UiToDsp>,
    offset: f64,
    bandwidth: Option<f64>,
) {
    if let Err(e) = dsp_tx.send(UiToDsp::SetVfoOffset(offset)) {
        tracing::warn!("VFO gesture DSP send failed: {e}");
        return;
    }
    if let Some(width) = bandwidth {
        let _ = dsp_tx.send(UiToDsp::SetBandwidth(width));
    }
    if let Some(cb) = callback.borrow().as_ref() {
        cb(offset);
    }
}

/// Scanner-locked click: map the click's X fraction onto the
/// locked absolute range and hand it to the wiring layer's
/// locked-click callback (which force-disables the scanner and
/// dispatches the absolute tune — see [`on_spectrum_click`]'s
/// rationale). Split out per the 50-NLOC gate (#819).
fn locked_click_to_tune(
    area: &gtk4::DrawingArea,
    shared: &SpectrumShared,
    lock: &super::handle::ScannerAxisLock,
    x: f64,
    width: f64,
) {
    if width <= 0.0 {
        return;
    }
    let frac = (x / width).clamp(0.0, 1.0);
    let abs_freq_hz = lock.min_hz + frac * (lock.max_hz - lock.min_hz);
    tracing::debug!(
        click_x = x,
        width,
        abs_freq_hz,
        "scanner-locked click-to-tune: dispatching absolute tune"
    );
    if let Some(cb) = shared.locked_click_callback.borrow().as_ref() {
        cb(abs_freq_hz);
    }
    area.queue_draw();
}

/// Attach a drag gesture for VFO center movement and bandwidth handle adjustment.
pub(super) fn attach_drag_gesture(
    area: &gtk4::DrawingArea,
    shared: &Rc<SpectrumShared>,
    dsp_tx: Option<std::sync::mpsc::Sender<UiToDsp>>,
) {
    let drag = gtk4::GestureDrag::new();
    let tuning = dsp_tx.is_some();

    // Snapshot of VFO state at drag start, for computing deltas.
    let drag_start_offset_hz: Rc<Cell<f64>> = Rc::new(Cell::new(0.0));
    let drag_start_bw_hz: Rc<Cell<f64>> = Rc::new(Cell::new(0.0));

    // On drag begin: determine if we're dragging a handle or the passband.
    let shared_begin = Rc::clone(shared);
    let start_offset = Rc::clone(&drag_start_offset_hz);
    let start_bw = Rc::clone(&drag_start_bw_hz);
    let area_weak_begin = area.downgrade();
    drag.connect_drag_begin(move |_gesture, x, _y| {
        let Some(area) = area_weak_begin.upgrade() else {
            return;
        };
        if shared_begin.selection.select.is_active() {
            shared_begin.selection.begin(x, area.width());
            return;
        }
        if tuning {
            on_drag_begin(&area, &shared_begin, &start_offset, &start_bw, x);
        }
    });

    // On drag update: move VFO or adjust bandwidth.
    let shared_update = Rc::clone(shared);
    let start_offset_update = Rc::clone(&drag_start_offset_hz);
    let start_bw_update = Rc::clone(&drag_start_bw_hz);
    let area_weak_update = area.downgrade();
    drag.connect_drag_update(move |_gesture, offset_x, _offset_y| {
        let Some(area) = area_weak_update.upgrade() else {
            return;
        };
        if shared_update.selection.select.is_active() {
            shared_update.selection.drag(offset_x, area.width(), false);
            return;
        }
        let Some(tx) = dsp_tx.as_ref() else { return };
        on_drag_update(
            &area,
            &shared_update,
            tx,
            &start_offset_update,
            &start_bw_update,
            offset_x,
        );
    });

    // On drag end: clear drag state.
    let shared_end = Rc::clone(shared);
    let area_end = area.downgrade();
    drag.connect_drag_end(move |_gesture, dx, _| {
        if let Some(area) = area_end.upgrade() {
            shared_end.selection.drag(dx, area.width(), true);
        }
        let mut vfo = shared_end.vfo_state.borrow_mut();
        vfo.dragging = false;
        vfo.bw_dragging = None;
    });

    area.add_controller(drag);
}

/// Drag-begin half of the VFO drag gesture: hit-test the press
/// position against the passband / bandwidth handles and record
/// the starting offset + bandwidth for delta math. Split out of
/// [`attach_drag_gesture`] per the 50-NLOC gate (#819).
fn on_drag_begin(
    area: &gtk4::DrawingArea,
    shared: &SpectrumShared,
    start_offset: &Cell<f64>,
    start_bw: &Cell<f64>,
    x: f64,
) {
    // Suppress drag entirely while the scanner-axis lock
    // is engaged. Drag-VFO and drag-bandwidth are inherently
    // single-channel operations; the wide multi-channel
    // axis has no compatible meaning. The user can still
    // click-to-tune (see `attach_click_gesture`'s lock-aware
    // path), which force-disables the scanner before
    // tuning. Per issue #563.
    if shared.scanner_axis_lock.borrow().is_some() {
        let mut vfo = shared.vfo_state.borrow_mut();
        vfo.dragging = false;
        vfo.bw_dragging = None;
        return;
    }
    let width = f64::from(area.width());
    let mut vfo = shared.vfo_state.borrow_mut();
    let hit = vfo.hit_test(x, width);

    start_offset.set(vfo.offset_hz);
    start_bw.set(vfo.bandwidth_hz);

    match hit {
        HitZone::LeftHandle => {
            vfo.bw_dragging = Some(BwHandle::Left);
            vfo.dragging = false;
        }
        HitZone::RightHandle => {
            vfo.bw_dragging = Some(BwHandle::Right);
            vfo.dragging = false;
        }
        HitZone::Passband => {
            vfo.dragging = true;
            vfo.bw_dragging = None;
        }
        HitZone::Outside => {
            // Click-to-tune is handled by the click gesture; drag from
            // outside does nothing.
            vfo.dragging = false;
            vfo.bw_dragging = None;
        }
    }
}

/// Drag-update half of the VFO drag gesture: move the passband or
/// resize via a bandwidth handle, dispatching the offset /
/// bandwidth to the DSP thread and the UI callback. Split out of
/// [`attach_drag_gesture`] per the 50-NLOC gate (#819).
fn on_drag_update(
    area: &gtk4::DrawingArea,
    shared: &SpectrumShared,
    dsp_tx: &std::sync::mpsc::Sender<UiToDsp>,
    start_offset: &Cell<f64>,
    start_bw: &Cell<f64>,
    offset_x: f64,
) {
    // Re-check the lock at every update tick. If the
    // scanner engaged mid-gesture (e.g. a Doppler retune
    // hit at the same moment the user started dragging),
    // bail and clear the local drag flags so subsequent
    // updates also short-circuit. Without this, a drag
    // begun before the lock engaged would keep emitting
    // `SetVfoOffset` / `SetBandwidth` against a wide
    // multi-channel axis where the math is meaningless.
    // Per `CodeRabbit` round 1 on PR #565.
    if shared.scanner_axis_lock.borrow().is_some() {
        let mut vfo = shared.vfo_state.borrow_mut();
        vfo.dragging = false;
        vfo.bw_dragging = None;
        return;
    }
    let width = f64::from(area.width());
    let mut vfo = shared.vfo_state.borrow_mut();

    if vfo.dragging {
        let delta_hz = vfo.pixels_to_hz(offset_x, width);
        vfo.offset_hz = start_offset.get() + delta_hz;
        let offset = vfo.offset_hz;
        drop(vfo);
        send_vfo_gesture(&shared.vfo_offset_callback, dsp_tx, offset, None);
        area.queue_draw();
    } else if let Some(handle) = vfo.bw_dragging
        && !vfo.bandwidth_locked
    {
        let delta_hz = vfo.pixels_to_hz(offset_x, width);
        apply_bw_handle_drag(
            &mut vfo,
            handle,
            delta_hz,
            start_bw.get(),
            start_offset.get(),
        );
        let offset = vfo.offset_hz;
        let width = vfo.bandwidth_hz;
        drop(vfo);
        send_vfo_gesture(&shared.vfo_offset_callback, dsp_tx, offset, Some(width));
        area.queue_draw();
    }
}

/// Apply a bandwidth-handle drag to the VFO: the dragged edge
/// moves by `delta_hz` while the opposite edge stays fixed, so
/// both the bandwidth and the centre offset update together
/// (post-clamp, the fixed edge is re-derived from the clamped
/// width). Split out of [`attach_drag_gesture`] per the 50-NLOC
/// gate (#819).
fn apply_bw_handle_drag(
    vfo: &mut VfoState,
    handle: BwHandle,
    delta_hz: f64,
    original_bw: f64,
    original_offset: f64,
) {
    match handle {
        BwHandle::Left => {
            // Moving the left edge: the left edge moves by delta,
            // but the right edge stays fixed.
            // right_edge = original_offset + original_bw/2 (fixed)
            // left_edge  = original_offset - original_bw/2 + delta
            // new_bw = right_edge - left_edge = original_bw - delta
            // new_center = (left_edge + right_edge) / 2
            let new_bw = original_bw - delta_hz;
            if new_bw > 0.0 {
                let right_edge = original_offset + original_bw / 2.0;
                vfo.bandwidth_hz = new_bw;
                vfo.clamp_bandwidth();
                vfo.offset_hz = right_edge - vfo.bandwidth_hz / 2.0;
            }
        }
        BwHandle::Right => {
            // Moving the right edge: the left edge stays fixed.
            let new_bw = original_bw + delta_hz;
            if new_bw > 0.0 {
                let left_edge = original_offset - original_bw / 2.0;
                vfo.bandwidth_hz = new_bw;
                vfo.clamp_bandwidth();
                vfo.offset_hz = left_edge + vfo.bandwidth_hz / 2.0;
            }
        }
    }
}

/// Attach a scroll-to-zoom gesture to a `DrawingArea`.
///
/// Scrolling zooms the frequency display range centered on the cursor position.
///
/// Attaches to BOTH spectrum panes (FFT plot + waterfall). They share one
/// `VfoState`, so a zoom on either pane must redraw both — otherwise the pane
/// that didn't receive the scroll keeps rendering the previous zoom range and
/// its VFO overlay / frequency axis drift out of alignment with the zoomed
/// pane. Most visible while paused, when no fresh FFT frames force a redraw.
/// Per #657.
pub(super) fn attach_scroll_gesture(
    fft_area: &gtk4::DrawingArea,
    waterfall_area: &gtk4::DrawingArea,
    shared: &Rc<SpectrumShared>,
) {
    for target in [fft_area, waterfall_area] {
        let scroll = gtk4::EventControllerScroll::new(
            gtk4::EventControllerScrollFlags::VERTICAL | gtk4::EventControllerScrollFlags::DISCRETE,
        );

        let shared = Rc::clone(shared);
        let target_weak = target.downgrade();
        let fft_weak = fft_area.downgrade();
        let waterfall_weak = waterfall_area.downgrade();
        scroll.connect_scroll(move |_controller, _dx, dy| {
            let Some(target) = target_weak.upgrade() else {
                return glib::Propagation::Stop;
            };
            let width = f64::from(target.width());

            // TODO: Anchor zoom on cursor position instead of display center.
            // GTK4 EventControllerScroll doesn't provide position in the scroll
            // signal. Add an EventControllerMotion to track the pointer and use
            // its last-known X coordinate here for cursor-centered zoom.
            let cursor_x = width / 2.0;

            let mut vfo = shared.vfo_state.borrow_mut();
            let cursor_hz = vfo.pixel_to_hz(cursor_x, width);

            // dy > 0 = scroll down = zoom out; dy < 0 = scroll up = zoom in.
            vfo.zoom(cursor_hz, -dy);
            shared.selection.cancel();
            drop(vfo);

            // Redraw BOTH panes — they share `vfo_state`, so a one-sided
            // queue_draw would strand the other pane on the old zoom. Per #657.
            if let Some(a) = fft_weak.upgrade() {
                a.queue_draw();
            }
            if let Some(a) = waterfall_weak.upgrade() {
                a.queue_draw();
            }

            glib::Propagation::Stop
        });

        target.add_controller(scroll);
    }
}

#[cfg(test)]
mod tests {
    use super::super::vfo_overlay::{BwHandle, MIN_BANDWIDTH_HZ, VfoState};
    use super::apply_bw_handle_drag;

    fn vfo() -> VfoState {
        VfoState {
            bandwidth_hz: 10_000.0,
            offset_hz: 0.0,
            ..VfoState::default()
        }
    }

    #[test]
    fn vfo_gesture_registers_one_reply_only_after_sending() {
        use super::UiToDsp;
        let callback = super::super::VfoOffsetCallback::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let offsets = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = offsets.clone();
        callback.replace(Some(Box::new(move |offset| {
            seen.borrow_mut().push(offset);
        })));
        super::send_vfo_gesture(&callback, &tx, 250.0, Some(12_500.0));
        assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetVfoOffset(250.0))));
        assert!(matches!(rx.try_recv(), Ok(UiToDsp::SetBandwidth(12_500.0))));
        drop(rx);
        super::send_vfo_gesture(&callback, &tx, 500.0, None);
        assert_eq!(offsets.borrow().as_slice(), &[250.0]);
    }

    #[test]
    fn left_handle_drag_keeps_right_edge_fixed() {
        // Dragging the left edge inward by +1 kHz: bandwidth shrinks
        // by the delta, and the center shifts by half of it so the
        // right edge (offset + bw/2 = +5 kHz) stays put.
        let mut v = vfo();
        apply_bw_handle_drag(&mut v, BwHandle::Left, 1_000.0, 10_000.0, 0.0);
        assert!((v.bandwidth_hz - 9_000.0).abs() < 1e-9);
        assert!((v.offset_hz - 500.0).abs() < 1e-9);
        assert!((v.offset_hz + v.bandwidth_hz / 2.0 - 5_000.0).abs() < 1e-9);
    }

    #[test]
    fn right_handle_drag_keeps_left_edge_fixed() {
        // Dragging the right edge outward by +1 kHz: bandwidth grows
        // by the delta, center shifts by half, left edge stays at
        // −5 kHz.
        let mut v = vfo();
        apply_bw_handle_drag(&mut v, BwHandle::Right, 1_000.0, 10_000.0, 0.0);
        assert!((v.bandwidth_hz - 11_000.0).abs() < 1e-9);
        assert!((v.offset_hz - 500.0).abs() < 1e-9);
        assert!((v.offset_hz - v.bandwidth_hz / 2.0 + 5_000.0).abs() < 1e-9);
    }

    #[test]
    fn over_shrink_clamps_to_minimum_bandwidth() {
        // A shrink that lands below the floor (but above zero) is
        // clamped to MIN_BANDWIDTH_HZ, and the offset is recomputed
        // from the CLAMPED width so the right edge stays fixed.
        let mut v = vfo();
        apply_bw_handle_drag(&mut v, BwHandle::Left, 9_800.0, 10_000.0, 0.0);
        assert!((v.bandwidth_hz - MIN_BANDWIDTH_HZ).abs() < 1e-9);
        assert!((v.offset_hz - (5_000.0 - MIN_BANDWIDTH_HZ / 2.0)).abs() < 1e-9);
    }

    #[test]
    fn drag_to_zero_or_negative_bandwidth_is_a_no_op() {
        // A delta that would take the width to exactly zero (or
        // negative) fails the `new_bw > 0.0` guard — the drag tick is
        // ignored and the VFO keeps its pre-drag geometry.
        let mut v = vfo();
        apply_bw_handle_drag(&mut v, BwHandle::Left, 10_000.0, 10_000.0, 0.0);
        assert!((v.bandwidth_hz - 10_000.0).abs() < 1e-9);
        assert!((v.offset_hz).abs() < 1e-9);
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn gtk_lrpt_lock_interrupts_a_drag_without_tuning_or_resizing() {
        use super::super::build::new_spectrum_shared;
        use std::cell::Cell;
        let shared = new_spectrum_shared();
        let area = gtk4::DrawingArea::new();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut vfo = shared.vfo_state.borrow_mut();
            vfo.bw_dragging = Some(BwHandle::Right);
            vfo.bandwidth_hz = 144_000.0;
            vfo.set_bandwidth_lock(true);
        }
        super::on_drag_update(
            &area,
            &shared,
            &tx,
            &Cell::new(0.0),
            &Cell::new(144_000.0),
            -36.0,
        );
        let vfo = shared.vfo_state.borrow();
        assert!(vfo.bw_dragging.is_none());
        assert!((vfo.bandwidth_hz - 144_000.0).abs() < f64::EPSILON);
        assert!(vfo.offset_hz.abs() < f64::EPSILON);
        assert!(rx.try_recv().is_err());
    }
}
