//! Exercise the actual scanner switch, DSP queue and GTK poll with no hardware.
use super::*;
use crate::messages::{RangeEventKind as Event, RangeReceiver, RangeRequest};
use crate::shortcuts::toggle_scanner;
use crate::sidebar::scanner_panel::{MODE_RANGE, ScannerPanel};
use sdr_scanner::range::{
    sweep::{Command, Phase, Status, Target, Visit},
    windows::ReceiverGeometry,
};
use serde_json::json;
use std::time::{Duration, Instant};

const LOW: u64 = 150_000_000;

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
                capture_rate_hz: 250_000,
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

fn window(req: &RangeRequest, v: Visit, total: usize) {
    req.emit_for_test(
        v,
        Event::Window {
            center_hz: LOW + 25_000,
            tuner_hz: 150_025_000,
            total,
            first_hz: LOW,
            last_hz: LOW + 50_000,
            effective_rate_hz: 250_000.0,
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

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn fresh_install_validates_before_f8_and_stops_while_tuning() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    assert!(panel.range.lower.text().is_empty());
    assert!(panel.range.upper.text().is_empty());
    panel.range.lower.set_text("150.0000001");
    panel.range.upper.set_text("149");
    toggle_scanner(&panel.master_switch);
    assert!(!panel.master_switch.is_active());
    panel.range.lower.set_text("150");
    assert!(panel.range.preview.has_css_class("error"));
    assert!(rig.rx.try_recv().is_err());
    rig.ready("150.013");
    let text = panel.range.preview.subtitle().unwrap();
    assert!(text.contains("150.012500") && text.contains("2 centers") && text.contains("1 window"));
    assert!(panel.range.upper.has_css_class("warning"));
    let req = rig.start();
    assert!(req.locked.is_empty());
    assert!(panel.master_switch.is_sensitive());
    assert!(rig.ctx.spectrum_handle.scanner_axis_lock().is_some());
    toggle_scanner(&panel.master_switch);
    rig.command(Command::Stop {
        session: req.session,
    });
    toggle_scanner(&panel.master_switch);
    assert!(rig.rx.try_recv().is_err());
    req.emit_for_test(visit(&req), Event::Stopped).unwrap();
    tick(panel);
    assert!(rig.ctx.spectrum_handle.scanner_axis_lock().is_none());
    assert!(panel.mode_row.is_sensitive());
    assert_eq!(panel.state_row.subtitle().as_deref(), Some("Stopped"));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn only_accepted_exclusions_persist_and_all_locked_recovers() {
    let rig = Rig::new(&json!({}));
    rig.ready("150");
    let panel = rig.panel();
    let req = rig.start();
    let v = visit(&req);
    let target = Target {
        visit: v,
        frequency_hz: LOW,
        first_end_sample: 1,
    };
    window(&req, v, 1);
    call(&req, target, Phase::Listening, false);
    tick(panel);
    action(panel, "Lock out").emit_clicked();
    rig.command(Command::Lockout(target));
    assert!(
        rig.ctx
            .state
            .range_search
            .selection()
            .unwrap()
            .lockouts
            .is_empty()
    );
    req.emit_for_test(v, Event::LockedOut(LOW)).unwrap();
    req.emit_for_test(v, Event::Empty).unwrap();
    tick(panel);
    rig.until(|| panel.range.exclusions.is_visible());
    assert!(panel.range.unlock.is_sensitive());
    assert!(panel.widget.measure(gtk4::Orientation::Horizontal, -1).0 <= 220);
    assert!(!panel.master_switch.is_sensitive());
    assert!(panel.master_row.subtitle().unwrap().contains("All locked"));
    panel.range.unlock.emit_clicked();
    rig.until(|| panel.master_switch.is_sensitive());
    assert!(!panel.range.exclusions.is_visible());
    let next = rig.start();
    assert!(next.locked.is_empty());
    assert!(next.session > req.session);
    next.emit_for_test(v, Event::Stopped).unwrap();
    tick(panel);
    assert!(panel.master_switch.is_active());
    next.emit_for_test(visit(&next), Event::Rejected("new geometry".into()))
        .unwrap();
    tick(panel);
    assert!(!panel.master_switch.is_active());
    assert!(panel.state_row.subtitle().unwrap().contains("new geometry"));
}

fn second_window(rig: &Rig) -> (Box<RangeRequest>, Target) {
    let panel = rig.panel();
    let ctx = &rig.ctx;
    assert!(
        panel
            .range
            .preview
            .subtitle()
            .unwrap()
            .contains("2 windows")
    );
    let req = rig.start();
    ctx.state.waterfall_window_minimized.set(true);
    assert!(!ctx.state.resolve_and_send_waterfall_gate());
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetFftEnabled(false))
    ));
    window(&req, visit(&req), 2);
    let v = Visit {
        serial: 1,
        window: 1,
        ..visit(&req)
    };
    window(&req, v, 2);
    let target = Target {
        visit: v,
        frequency_hz: LOW,
        first_end_sample: 21,
    };
    call(&req, target, Phase::Listening, false);
    tick(panel);
    assert!(panel.window_row.subtitle().unwrap().contains("2 of 2"));
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.000000 MHz")
    );
    let axis = ctx.spectrum_handle.scanner_axis_lock().unwrap();
    assert_eq!(axis.active_channel_hz, Some(150_000_000.0));
    assert_eq!(axis.cluster_center_hz, Some(LOW + 25_000));
    (req, target)
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn held_call_and_latest_window_survive_minimize_and_panel_rebuild() {
    let rig = Rig::new(&json!({}));
    rig.ready("150.1875");
    let panel = rig.panel();
    let ctx = &rig.ctx;
    let manual = ctx.state.center_frequency.get();
    let (req, target) = second_window(&rig);
    let old = action(panel, "Skip");
    action(panel, "Hold").emit_clicked();
    rig.command(Command::Hold(target));
    call(&req, target, Phase::HeldQuiet, true);
    tick(panel);
    let rebuilt = connect(&ctx.state, &ctx.spectrum_handle);
    let new = &rebuilt.scanner;
    assert!(new.master_switch.is_active());
    assert_eq!(new.mode_row.selected(), MODE_RANGE);
    assert_eq!(new.state_row.subtitle().as_deref(), Some("Held · quiet"));
    action(new, "Resume").emit_clicked();
    rig.command(Command::Resume(target));
    let next = Target {
        first_end_sample: 64,
        ..target
    };
    call(&req, next, Phase::Waiting, false);
    window(&req, visit(&req), 2);
    tick(panel);
    tick(new);
    assert_eq!(
        new.state_row.subtitle().as_deref(),
        Some("Waiting for reply")
    );
    old.emit_clicked();
    action(new, "Skip").emit_clicked();
    rig.command(Command::Skip(next));
    assert!(rig.rx.try_recv().is_err());
    assert_eq!(ctx.state.center_frequency.get().to_bits(), manual.to_bits());
}

fn verify_opening(req: &RangeRequest, panel: &ScannerPanel, v: Visit) {
    for (phase, label) in [
        (Phase::Searching, "Searching"),
        (Phase::Verifying, "Verifying"),
    ] {
        req.emit_for_test(
            v,
            Event::Status(Status {
                visit: v,
                phase,
                held: false,
                target: None,
            }),
        )
        .unwrap();
        tick(panel);
        assert_eq!(panel.state_row.subtitle().as_deref(), Some(label));
        assert!(!panel.range.actions.is_visible());
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn late_click_and_bookmark_events_cannot_affect_a_new_call() {
    let rig = Rig::new(&json!({}));
    rig.ready("150.05");
    let panel = rig.panel();
    let req = rig.start();
    let v = visit(&req);
    window(&req, v, 1);
    verify_opening(&req, panel, v);
    let target = Target {
        visit: v,
        frequency_hz: LOW,
        first_end_sample: 23,
    };
    call(&req, target, Phase::Listening, false);
    tick(panel);
    let old_lockout = action(panel, "Lock out");
    let next = Target {
        first_end_sample: 33,
        ..target
    };
    call(&req, next, Phase::Listening, false);
    tick(panel);
    old_lockout.emit_clicked();
    handle_dsp_message(hop(HOP), &rig.ctx);
    handle_dsp_message(DspToUi::ScannerEmptyRotation, &rig.ctx);
    assert!(panel.master_switch.is_active());
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.000000 MHz")
    );
    action(panel, "Skip").emit_clicked();
    rig.command(Command::Skip(next));
    assert!(rig.rx.try_recv().is_err());
    assert!(
        rig.ctx
            .state
            .range_search
            .selection()
            .unwrap()
            .lockouts
            .is_empty()
    );
}

fn restored() -> Rig {
    let settings = sdr_scanner::range::RangeSettings {
        direction: sdr_scanner::range::Direction::Down,
        hang_ms: 900,
        dwell_ms: 140,
        ..sdr_scanner::range::RangeSettings::new(LOW, LOW + 25_000)
    };
    Rig::new(&json!({
        "scanner_cluster":true,"scanner_cluster_priority_interruption":true,
        "range_search":{"version":1, "mode":"nfm","settings":settings, "lockouts":[{
            "grid":{"lower_hz":LOW,"upper_hz":LOW+25_000,"spacing_hz":12_500,"mode":"nfm"},
            "channels_hz":[LOW]
        }]}
    }))
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn restored_settings_and_lockouts_are_independent_of_bookmark_choices() {
    use sidebar::navigation_panel::Bookmark;
    let rig = restored();
    let state = &rig.ctx.state;
    let panels = connect(state, &rig.ctx.spectrum_handle);
    let mut bookmark = Bookmark::new("Stored", LOW, DemodMode::Nfm, 12_500.0);
    bookmark.scan_enabled = true;
    bookmark.priority = 3;
    panels.bookmarks.bookmarks.borrow_mut().push(bookmark);
    let panel = &panels.scanner;
    assert_eq!(panel.range.lower.text(), "150.000000");
    assert_eq!(panel.range.direction.selected(), 1);
    assert_eq!(panel.range.hang.value().to_bits(), 900.0_f64.to_bits());
    assert_eq!(panel.range.dwell.value().to_bits(), 140.0_f64.to_bits());
    assert!(panel.priority_row.is_active());
    assert!(!panel.priority_row.is_visible());
    let saved = state.range_search.selection().unwrap();
    assert_eq!(saved.lockouts.into_iter().collect::<Vec<_>>(), [LOW]);
    state
        .config
        .read(|v| assert_eq!(v["scanner_cluster"], true));
    panel.mode_row.set_selected(1);
    assert!(panel.priority_row.is_visible());
    assert!(!panel.range.grid.is_visible());
    toggle_scanner(&panel.master_switch);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::StartBookmarkCluster {
            priority_interruption: true,
            ..
        })
    ));
    toggle_scanner(&panel.master_switch);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(false))
    ));
    panel.mode_row.set_selected(0);
    toggle_scanner(&panel.master_switch);
    assert!(matches!(
        rig.rx.try_recv(),
        Ok(UiToDsp::SetScannerEnabled(true))
    ));
    let stored = panels.bookmarks.bookmarks.borrow();
    assert!(stored[0].scan_enabled);
    assert_eq!(stored[0].priority, 3);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn disabled_preflight_has_a_reason_and_a_late_reply_cannot_allow_start() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    rig.ctx.state.is_running.set(false);
    panel.range.lower.set_text("150");
    panel.range.upper.set_text("150.1");
    rig.until(|| panel.master_row.subtitle().unwrap().contains("Play"));
    assert!(!panel.master_switch.is_sensitive());
    rig.ctx.state.is_running.set(true);
    tick(panel);
    let UiToDsp::InspectRange(reply) = rig.rx.try_recv().unwrap() else {
        unreachable!()
    };
    reply
        .try_send(Ok(RangeReceiver {
            unavailable: Some("Enable squelch".into()),
            ..rig.snapshot()
        }))
        .unwrap();
    tick(panel);
    assert!(panel.master_row.subtitle().unwrap().contains("squelch"));
    assert!(!panel.master_switch.is_sensitive());
    rig.ready("150.2");
    rig.ctx.state.wefax_enabled.set(true);
    toggle_scanner(&panel.master_switch);
    assert!(!panel.master_switch.is_active());
    assert!(panel.master_row.subtitle().unwrap().contains("WEFAX"));
    assert!(rig.rx.try_recv().is_err());
    rig.ctx.state.wefax_enabled.set(false);
    panel.range.upper.set_text("151");
    std::thread::sleep(Duration::from_millis(200));
    tick(panel);
    let UiToDsp::InspectRange(late) = rig.rx.try_recv().unwrap() else {
        unreachable!()
    };
    panel.range.upper.set_text("invalid");
    assert!(late.try_send(Ok(rig.snapshot())).is_err());
    tick(panel);
    assert!(!panel.master_switch.is_sensitive());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn keyboard_focus_units_and_actions_fit_the_sidebar() {
    let rig = Rig::new(&json!({}));
    let panel = rig.panel();
    let rows = &panel.range;
    let window_widget = gtk4::Window::builder()
        .default_width(220)
        .default_height(600)
        .child(&panel.widget)
        .build();
    window_widget.present();
    assert!(rows.lower.title().contains("MHz"));
    assert!(rows.bandwidth.title().contains("kHz"));
    assert!(rows.lower.grab_focus());
    assert!(panel.widget.child_focus(gtk4::DirectionType::TabForward));
    rig.ready("150.05");
    assert!(panel.master_switch.grab_focus());
    let req = rig.start();
    let v = visit(&req);
    window(&req, v, 1);
    call(
        &req,
        Target {
            visit: v,
            frequency_hz: LOW,
            first_end_sample: 32,
        },
        Phase::HeldQuiet,
        true,
    );
    tick(panel);
    for label in ["Resume", "Skip", "Lock out"] {
        let button = action(panel, label);
        assert!(button.grab_focus());
    }
    let width = |widget: &gtk4::Widget| widget.measure(gtk4::Orientation::Horizontal, -1).0;
    let page = width(panel.widget.upcast_ref());
    let actions = width(rows.actions.upcast_ref());
    let grid = width(rows.grid.upcast_ref());
    let timing = width(rows.timing.upcast_ref());
    let mode = width(panel.mode_row.upcast_ref());
    window_widget.close();
    assert!(
        page <= 220,
        "minimum {page}px: actions {actions}, grid {grid}, timing {timing}, mode {mode}"
    );
}
