//! Explicit range marking. Both panes use the same displayed RF axis.
//! The receiver owns the capture geometry, GTK supplies logical pixels.
use super::SpectrumHandle;
use gtk4::{cairo, gdk, glib, prelude::*};
use sdr_core::fft_buffer::FftGeometry;
use std::{cell::Cell, rc::Rc};

const HELP: &str = "Drag on either pane or use ←/→ for the lower limit and Shift+←/→ for the upper limit. Esc cancels.";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Axis {
    frame: FftGeometry,
    left: f64,
    right: f64,
}

impl Axis {
    /// Center is displayed RF. The converter offset belongs to tuner
    /// validation only, adding it here would shift both endpoints twice.
    fn new(frame: FftGeometry, start: f64, end: f64) -> Option<Self> {
        let left = frame.center_hz + start;
        let right = frame.center_hz + end;
        (frame.local_tuner
            && frame.cluster_center_hz.is_none()
            && left.is_finite()
            && right.is_finite()
            && right > left
            && right > 0.0)
            .then_some(Self { frame, left, right })
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn hz(self, fraction: f64) -> u64 {
        (self.right - self.left)
            .mul_add(fraction.clamp(0.0, 1.0), self.left)
            .round() as u64
    }
}

#[derive(Clone, Copy, Debug)]
struct Mark {
    axis: Axis,
    anchor: f64,
    edge: f64,
    drag: Option<(f64, i32)>,
}

impl Mark {
    fn full(axis: Axis) -> Self {
        Self {
            axis,
            anchor: 0.0,
            edge: 1.0,
            drag: None,
        }
    }

    fn limits(self) -> (u64, u64) {
        let a = self.axis.hz(self.anchor);
        let b = self.axis.hz(self.edge);
        (a.min(b), a.max(b))
    }

    fn begin(&mut self, x: f64, width: i32) {
        let fraction = (x / f64::from(width)).clamp(0.0, 1.0);
        self.anchor = fraction;
        self.edge = fraction;
        self.drag = Some((x, width));
    }

    fn adjust(&mut self, upper: bool, delta: f64) {
        let (lo, hi) = (self.anchor.min(self.edge), self.anchor.max(self.edge));
        self.anchor = if upper {
            lo
        } else {
            (lo + delta).clamp(0.0, hi)
        };
        self.edge = if upper {
            (hi + delta).clamp(lo, 1.0)
        } else {
            hi
        };
        self.drag = None;
    }
}

pub(crate) struct Tool {
    frame: Cell<Option<FftGeometry>>,
    mark: Cell<Option<Mark>>,
    pub(crate) select: gtk4::ToggleButton,
    pub(crate) search: gtk4::Button,
    readout: gtk4::Label,
    panes: [glib::WeakRef<gtk4::DrawingArea>; 2],
    pub(crate) sidebar: glib::WeakRef<gtk4::ToggleButton>,
}

impl SpectrumHandle {
    pub(crate) fn selection_axis(&self, state: &crate::state::AppState) -> Option<Axis> {
        let frame = self.selection.frame.get()?;
        if frame.source_id != state.source_id.get()
            || frame.center_hz.to_bits() != state.center_frequency.get().to_bits()
            || (frame.converter_offset_hz - state.converter_offset_mhz.get() * 1_000_000.0).abs()
                > 0.01
        {
            return None;
        }
        let vfo = self.vfo_state.borrow();
        if self.scanner_axis_lock().is_some()
            || vfo.bandwidth_locked
            || vfo.dragging
            || vfo.bw_dragging.is_some()
        {
            return None;
        }
        Axis::new(frame, vfo.display_start_hz, vfo.display_end_hz)
    }
}

impl Tool {
    pub(super) fn new() -> Rc<Self> {
        let select = gtk4::ToggleButton::with_label("Select range");
        select.set_tooltip_text(Some("Play a local Airspy or RTL-SDR to select a range"));
        select.set_sensitive(false);
        let search = gtk4::Button::with_label("Search this range");
        search.set_visible(false);
        search.set_tooltip_text(Some("Review the limits in Scanner before starting"));
        let readout = gtk4::Label::new(None);
        readout.set_visible(false);
        readout.set_can_target(false);
        Rc::new(Self {
            frame: Cell::default(),
            mark: Cell::default(),
            select,
            search,
            readout,
            panes: Default::default(),
            sidebar: glib::WeakRef::new(),
        })
    }

    pub(super) fn install(
        self: &Rc<Self>,
        overlay: &gtk4::Overlay,
        fft: &gtk4::DrawingArea,
        waterfall: &gtk4::DrawingArea,
    ) {
        self.panes[0].set(Some(fft));
        self.panes[1].set(Some(waterfall));
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        bar.set_halign(gtk4::Align::Start);
        bar.set_valign(gtk4::Align::Start);
        bar.set_margin_top(8);
        bar.set_margin_start(8);
        self.select.add_css_class("osd");
        self.search.add_css_class("suggested-action");
        bar.append(&self.select);
        bar.append(&self.search);
        overlay.add_overlay(&bar);
        self.readout.add_css_class("osd");
        self.readout.set_halign(gtk4::Align::Center);
        self.readout.set_valign(gtk4::Align::End);
        self.readout.set_margin_bottom(8);
        self.readout.set_wrap(true);
        overlay.add_overlay(&self.readout);
        for button in [
            self.select.upcast_ref::<gtk4::Widget>(),
            self.search.upcast_ref(),
        ] {
            let keys = gtk4::EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, modifiers| {
                if weak.upgrade().is_some_and(|tool| tool.key(key, modifiers)) {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            button.add_controller(keys);
        }
    }

    /// Capture Escape across the whole window, including when focus has
    /// moved to a sidebar field. Arrow keys stay local to the tool buttons.
    pub(crate) fn escape_controller(self: &Rc<Self>) -> gtk4::EventControllerKey {
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(tool) = weak.upgrade()
                && tool.mark.get().is_some()
            {
                tool.cancel();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        keys
    }

    #[cfg(test)]
    pub(crate) fn pane(&self, index: usize) -> gtk4::DrawingArea {
        self.panes[index]
            .upgrade()
            .expect("pane still owned by SpectrumHandle")
    }

    pub(super) fn capture(&self, frame: FftGeometry) {
        if self.frame.replace(Some(frame)) != Some(frame) {
            self.cancel();
        }
    }

    pub(super) fn invalidate(&self) {
        self.frame.set(None);
        self.cancel();
        self.select.set_sensitive(false);
    }

    pub(crate) fn refresh(&self, axis: Option<Axis>) {
        if self.mark.get().is_some_and(|mark| Some(mark.axis) != axis) {
            self.cancel();
        }
        let ready = axis.is_some();
        if self.select.is_sensitive() != ready {
            self.select.set_sensitive(ready);
            self.select.set_tooltip_text(Some(if ready {
                HELP
            } else {
                "Select a range during local reception with the scanner stopped"
            }));
        }
    }

    pub(crate) fn toggle(&self, axis: Option<Axis>) {
        if self.select.is_active()
            && let Some(axis) = axis
        {
            self.select.grab_focus();
            self.update(Mark::full(axis));
            return;
        }
        self.mark.set(None);
        self.search.set_visible(false);
        self.readout.set_visible(false);
        self.select.set_active(false);
        self.redraw();
    }

    pub(crate) fn cancel(&self) {
        self.select.set_active(false);
    }

    pub(crate) fn marked(&self, axis: Option<Axis>) -> Option<(u64, u64)> {
        let mark = self.mark.get()?;
        let (low, high) = mark.limits();
        (Some(mark.axis) == axis && low < high && mark.drag.is_none()).then_some((low, high))
    }

    fn key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let Some(mut mark) = self.mark.get() else {
            return false;
        };
        let delta = match key {
            gdk::Key::Left => -0.01,
            gdk::Key::Right => 0.01,
            _ => return false,
        };
        mark.adjust(modifiers.contains(gdk::ModifierType::SHIFT_MASK), delta);
        self.update(mark);
        true
    }

    /// The same selection controller works on both panes. It never receives a
    /// DSP sender and cannot move the VFO or change a filter.
    pub(super) fn drag_gesture(self: &Rc<Self>) -> gtk4::GestureDrag {
        let gesture = gtk4::GestureDrag::new();
        let tool = Rc::clone(self);
        gesture.connect_drag_begin(move |drag, x, _| {
            if let Some(area) = drag.widget() {
                tool.begin(x, area.width());
            }
        });
        let tool = Rc::clone(self);
        gesture.connect_drag_update(move |drag, dx, _| {
            if let Some(area) = drag.widget() {
                tool.drag(dx, area.width(), false);
            }
        });
        let tool = Rc::clone(self);
        gesture.connect_drag_end(move |drag, dx, _| {
            if let Some(area) = drag.widget() {
                tool.drag(dx, area.width(), true);
            }
        });
        gesture
    }

    fn begin(&self, x: f64, width: i32) {
        if let Some(mut mark) = self.mark.get()
            && width > 0
            && x.is_finite()
        {
            mark.begin(x, width);
            self.select.grab_focus();
            self.update(mark);
        }
    }

    fn drag(&self, dx: f64, width: i32, finished: bool) {
        let Some(mut mark) = self.mark.get() else {
            return;
        };
        let Some((start, original)) = mark.drag else {
            return;
        };
        if original != width || !dx.is_finite() {
            self.cancel();
            return;
        }
        mark.edge = ((start + dx) / f64::from(width)).clamp(0.0, 1.0);
        if finished {
            mark.drag = None;
        }
        self.update(mark);
    }

    fn update(&self, mark: Mark) {
        self.mark.set(Some(mark));
        let (low, high) = mark.limits();
        let mhz = |hz: u64| format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000);
        self.readout.set_label(&format!(
            "{} – {} MHz  ·  {} Hz wide\n{HELP}",
            mhz(low),
            mhz(high),
            high - low
        ));
        self.readout.set_visible(true);
        self.search.set_visible(true);
        self.search.set_sensitive(low < high && mark.drag.is_none());
        self.redraw();
    }

    fn redraw(&self) {
        for pane in &self.panes {
            if let Some(pane) = pane.upgrade() {
                pane.queue_draw();
            }
        }
    }

    pub(super) fn paint(&self, cr: &cairo::Context, width: i32, height: i32) {
        let Some(mark) = self.mark.get() else { return };
        let w = f64::from(width);
        let _ = cr.save();
        cr.rectangle(
            mark.anchor.min(mark.edge) * w,
            0.0,
            (mark.anchor - mark.edge).abs() * w,
            f64::from(height),
        );
        cr.set_source_rgba(1.0, 0.75, 0.15, 0.18);
        let _ = cr.fill_preserve();
        cr.set_source_rgb(1.0, 0.8, 0.25);
        cr.set_dash(&[6.0, 4.0], 0.0);
        cr.set_line_width(2.0);
        let _ = cr.stroke();
        let _ = cr.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis() -> Axis {
        let frame = FftGeometry {
            local_tuner: true,
            center_hz: 7_100_000.0,
            span_hz: 2_500_000.0,
            converter_offset_hz: 120_000_000.0,
            ..FftGeometry::default()
        };
        Axis::new(frame, -12_500.0, 37_500.0).expect("zoomed and panned RF axis")
    }

    #[test]
    fn logical_pixels_cover_the_zoomed_rf_axis_at_any_scale() {
        let axis = axis();
        assert_eq!(axis.hz(-0.1), 7_087_500);
        assert_eq!(axis.hz(1.1), 7_137_500);
        for width in [400, 800, 1320] {
            let mut mark = Mark::full(axis);
            mark.begin(f64::from(width) * 0.25, width);
            assert_eq!(mark.limits(), (7_100_000, 7_100_000));
            mark.edge = 0.75;
            assert_eq!(mark.limits(), (7_100_000, 7_125_000));
            std::mem::swap(&mut mark.anchor, &mut mark.edge);
            assert_eq!(mark.limits(), (7_100_000, 7_125_000));
        }
    }

    #[test]
    fn endpoints_round_once_to_nearest_hz() {
        let axis = axis();
        assert_eq!(axis.hz(0.250_009), 7_100_000);
        assert_eq!(axis.hz(0.250_010), 7_100_001);
        assert_eq!(axis.hz(0.250_011), 7_100_001);
        assert!(Axis::new(axis.frame, f64::NAN, 1.0).is_none());
        assert!(Axis::new(axis.frame, 1.0, 1.0).is_none());
    }
}
