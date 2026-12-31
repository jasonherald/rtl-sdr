//! Exercise the actual scanner switch, DSP queue and GTK poll with no hardware.
use super::*;
use crate::messages::{RangeEventKind as Event, RangeReceiver, RangeRequest};
use crate::sidebar::scanner_panel::{MODE_RANGE, ScannerPanel};
use sdr_scanner::range::{
    sweep::{Command, Phase, Status, Target, Visit},
    windows::ReceiverGeometry,
};
use serde_json::json;
use std::time::{Duration, Instant};

mod bookmarks;
mod calls;
mod controls;
mod handoff;
mod history;
mod selection;
mod voice_choice;

fn toggle_scanner(switch: &gtk4::Switch) {
    let f8 = crate::shortcuts::scanner_action(switch);
    assert!(f8.activate(gtk4::ShortcutActionFlags::empty(), switch, None));
}

const LOW: u64 = 150_000_000;
const SAMPLE_RATE_HZ: u32 = 250_000;

struct Rig {
    ctx: DspEventCtx,
    rx: mpsc::Receiver<UiToDsp>,
}

fn connect(
    state: &Rc<AppState>,
    spectrum: &Rc<spectrum::SpectrumHandle>,
) -> sidebar::SidebarPanels {
    let panels = sidebar::build_panels();
    panels.bookmarks.bookmarks.borrow_mut().clear();
    crate::window::scanner::connect_scanner_panel(
        &panels,
        state,
        &state.config,
        spectrum,
        &adw::ToastOverlay::new(),
    );
    panels
}

fn tick(panel: &ScannerPanel) {
    panel.range_tick.get().unwrap()();
}

impl Rig {
    fn new(root: &serde_json::Value) -> Self {
        adw::init().unwrap();
        let (tune, rx) = test_support::receiver_with_config(root);
        let panels = connect(&tune.state, &tune.spectrum_handle);
        tune.state.is_running.set(true);
        panels.scanner.mode_row.set_selected(MODE_RANGE);
        Self {
            ctx: test_support::dispatcher(tune, &panels),
            rx,
        }
    }

    fn panel(&self) -> &ScannerPanel {
        &self.ctx.scanner_panel
    }

    fn snapshot(&self) -> RangeReceiver {
        RangeReceiver {
            geometry: ReceiverGeometry {
                source_id: self.ctx.state.source_id.get().0,
                capture_rate_hz: SAMPLE_RATE_HZ,
                converter_offset_hz: 0.0,
                min_tuner_hz: 24_000_000,
                max_tuner_hz: 1_700_000_000,
                decimation: 1,
            },
            center_hz: 150_093_750,
            bands: std::iter::once(24_000_000..=1_700_000_000).collect(),
            unavailable: None,
        }
    }

    fn until(&self, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "timeout at {:?}",
                self.panel().master_row.subtitle()
            );
            tick(self.panel());
            for message in self.rx.try_iter() {
                let UiToDsp::InspectRange(tx) = message else {
                    unreachable!("unexpected command during preview {message:?}")
                };
                tx.try_send(Ok(self.snapshot())).unwrap();
            }
            glib::MainContext::ref_thread_default().iteration(false);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn ready(&self, upper: &str) {
        let panel = self.panel();
        panel.range.lower.set_text("150");
        panel.range.upper.set_text(upper);
        self.until(|| panel.master_switch.is_sensitive());
    }

    fn start(&self) -> Box<RangeRequest> {
        toggle_scanner(&self.panel().master_switch);
        let UiToDsp::StartRangeSearch(req) = self.rx.try_recv().unwrap() else {
            unreachable!()
        };
        assert!(!self.panel().mode_row.is_sensitive());
        assert!(!self.panel().range.grid.is_sensitive());
        assert!(self.panel().master_switch.is_active());
        req
    }

    fn command(&self, expected: Command) {
        assert!(matches!(self.rx.try_recv(), Ok(UiToDsp::RangeSearch(c)) if c == expected));
    }
}

fn visit(req: &RangeRequest) -> Visit {
    Visit {
        session: req.session,
        serial: 0,
        window: 0,
    }
}

fn window(req: &RangeRequest, v: Visit) {
    let windows = req.prepared_windows_for_test().unwrap();
    let w = &windows[v.window];
    req.emit_for_test(
        v,
        Event::Window {
            center_hz: w.center_hz,
            tuner_hz: w.tuner_hz,
            total: windows.len(),
            first_hz: w.channels_hz()[0],
            last_hz: *w.channels_hz().last().unwrap(),
            effective_rate_hz: f64::from(SAMPLE_RATE_HZ),
        },
    )
    .unwrap();
}

fn call(req: &RangeRequest, target: Target, phase: Phase, held: bool) {
    let visit = target.visit;
    req.emit_for_test(
        visit,
        Event::Status(Status {
            visit,
            phase,
            held,
            target: Some(target),
        }),
    )
    .unwrap();
}

fn action(panel: &ScannerPanel, name: &str) -> gtk4::Button {
    let mut child = panel.range.actions.first_child();
    while let Some(widget) = child {
        let button = widget.downcast::<gtk4::Button>().unwrap();
        if button.label().as_deref() == Some(name) {
            return button;
        }
        child = button.next_sibling();
    }
    unreachable!("missing {name}");
}
