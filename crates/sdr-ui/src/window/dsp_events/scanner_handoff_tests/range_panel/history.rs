//! Script the same receiver subscription that is drained by the GTK poll.
use super::*;
use crate::messages::RangeHit;
use sdr_transcription::TranscriptChannel;
use std::{sync::Arc, time::SystemTime};

const HIGH: u64 = LOW + 12_500;
const FIRST_BLOCK_SAMPLES: u64 = 100;
const ACTIVE_SAMPLES: u64 = 31_250;
const LAST_OPEN_OFFSET: u64 = 50_000;
const END_OFFSET: u64 = 200_000;
const PEAK_IF_DBFS: f32 = -34.75;

fn search() -> (Rig, Box<RangeRequest>) {
    let rig = Rig::new(&json!({}));
    rig.ready("150.05");
    let req = rig.start();
    window(&req, visit(&req));
    (rig, req)
}

pub(super) fn begin(req: &RangeRequest, hz: u64, n: u64) -> Target {
    let start_sample = n * u64::from(SAMPLE_RATE_HZ);
    let target = Target {
        frequency_hz: hz,
        visit: visit(req),
        first_end_sample: start_sample + FIRST_BLOCK_SAMPLES,
    };
    let hit = RangeHit {
        target,
        mode: DemodMode::Nfm,
        bandwidth_hz: req.grid.settings().bandwidth_hz,
        start_sample,
        transcript: Arc::new(TranscriptChannel {
            name: "Range".into(),
            frequency_hz: hz,
            switched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + n),
        }),
    };
    req.emit_for_test(target.visit, Event::HitStarted(hit))
        .unwrap();
    target
}

pub(super) fn end(req: &RangeRequest, t: Target) {
    let start_sample = t.first_end_sample - FIRST_BLOCK_SAMPLES;
    req.emit_for_test(
        t.visit,
        Event::HitEnded {
            target: t,
            active_samples: ACTIVE_SAMPLES,
            peak_if_dbfs: Some(PEAK_IF_DBFS),
            tones: crate::messages::RangeTones::default(),
            end_sample: start_sample + END_OFFSET,
            last_open_sample: start_sample + LAST_OPEN_OFFSET,
            interrupted: false,
        },
    )
    .unwrap();
}

pub(super) fn burst(req: &RangeRequest, hz: u64, n: u64) {
    end(req, begin(req, hz, n));
}

fn row(panel: &ScannerPanel, index: i32) -> adw::ActionRow {
    panel
        .history
        .list
        .row_at_index(index)
        .unwrap()
        .downcast()
        .unwrap()
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn hidden_panel_ignores_probes_and_shows_one_confirmed_call_with_units() {
    let (rig, req) = search();
    let panel = rig.panel();
    panel.widget.set_visible(false);
    rig.ctx.state.waterfall_user_enabled.set(false);
    assert!(!rig.ctx.state.resolve_and_send_waterfall_gate());
    req.emit_for_test(
        visit(&req),
        Event::Status(Status {
            visit: visit(&req),
            phase: Phase::Verifying,
            held: false,
            target: None,
        }),
    )
    .unwrap();
    tick(panel);
    assert!(panel.history.list.row_at_index(0).is_none());
    let t = begin(&req, HIGH, 1);
    call(&req, t, Phase::Listening, false);
    call(&req, t, Phase::Waiting, false);
    call(&req, t, Phase::Listening, false);
    end(&req, t);
    end(&req, t);
    crate::window::poll_receiver_display(&rig.ctx, &sdr_core::SharedFftBuffer::new(4));
    panel.widget.set_visible(true);
    let hit = row(panel, 0);
    assert_eq!(hit.title(), "150.012500 MHz");
    let text = hit.subtitle().unwrap();
    assert!(text.contains("1 call · 0.125 s active") && text.contains("-34.8 dBFS"));
    assert!(panel.history.list.row_at_index(1).is_none());
    panel.history.list.select_row(Some(&hit));
    let details = panel.history.details.subtitle().unwrap();
    assert!(details.contains("NFM · 12.500 kHz"));
    let heard = jiff::Timestamp::from_second(1_700_000_001)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::system());
    assert!(text.contains(&format!("Last heard {}", heard.strftime("%H:%M:%S"))));
    assert!(details.contains(&format!("First {}", heard.strftime("%Y-%m-%d %H:%M:%S"))));
    assert!(details.contains(&format!("Last {}", heard.strftime("%Y-%m-%d %H:%M:%S"))));
    assert!(panel.widget.measure(gtk4::Orientation::Horizontal, -1).0 <= 220);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn highlighted_frequency_stays_selected_through_sort_new_owner_and_rebuild() {
    let (rig, req) = search();
    let panel = rig.panel();
    end(&req, begin(&req, LOW, 1));
    end(&req, begin(&req, HIGH, 2));
    tick(panel);
    let low = row(panel, 1);
    assert_eq!(low.title(), "150.000000 MHz");
    panel.history.list.select_row(Some(&low));
    panel.history.sort.set_selected(1);
    assert_eq!(low, row(panel, 0));
    assert!(low.is_selected());
    let high = begin(&req, HIGH, 3);
    call(&req, high, Phase::Listening, false);
    tick(panel);
    panel.history.sort.set_selected(2);
    assert_eq!(low, row(panel, 1));
    assert!(low.is_selected());
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.012500 MHz")
    );
    assert!(row(panel, 0).subtitle().unwrap().contains("2 calls"));
    assert!(
        panel
            .history
            .details
            .subtitle()
            .unwrap()
            .contains("150.000000 MHz")
    );
    let rebuilt = connect(&rig.ctx.state, &rig.ctx.spectrum_handle);
    assert_eq!(rebuilt.scanner.history.sort.selected(), 2);
    assert!(row(&rebuilt.scanner, 1).is_selected());
    panel.history.clear.emit_clicked();
    assert_eq!(row(&rebuilt.scanner, 1).title(), "150.000000 MHz");
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn clearing_a_held_call_leaves_locks_reception_and_the_next_call_intact() {
    let (rig, req) = search();
    let panel = rig.panel();
    let v = visit(&req);
    end(&req, begin(&req, HIGH, 1));
    req.emit_for_test(v, Event::LockedOut(HIGH)).unwrap();
    let held = begin(&req, LOW, 2);
    call(&req, held, Phase::Listening, true);
    tick(panel);
    panel.history.clear.emit_clicked();
    assert!(!panel.history.group.is_visible());
    assert!(panel.master_switch.is_active());
    assert!(action(panel, "Resume").is_sensitive());
    assert!(
        rig.ctx
            .state
            .range_search
            .selection()
            .unwrap()
            .lockouts
            .contains(&HIGH)
    );
    end(&req, held);
    call(&req, held, Phase::HeldQuiet, true);
    tick(panel);
    assert!(panel.history.list.row_at_index(0).is_none());
    let next = begin(&req, LOW, 3);
    call(&req, next, Phase::Listening, true);
    tick(panel);
    assert!(row(panel, 0).subtitle().unwrap().contains("1 call"));
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn stopped_search_survives_refusal_until_a_new_confirmed_window() {
    let (rig, req) = search();
    let panel = rig.panel();
    end(&req, begin(&req, LOW, 1));
    toggle_scanner(&panel.master_switch);
    rig.command(Command::Stop {
        session: req.session,
    });
    req.emit_for_test(visit(&req), Event::Stopped).unwrap();
    tick(panel);
    let prior = row(panel, 0);
    panel.history.list.select_row(Some(&prior));
    rig.until(|| panel.master_switch.is_sensitive());
    let refused = rig.start();
    refused
        .emit_for_test(visit(&refused), Event::Rejected("busy".into()))
        .unwrap();
    tick(panel);
    assert_eq!(prior, row(panel, 0));
    assert!(prior.is_selected());
    rig.until(|| panel.master_switch.is_sensitive());
    let restarted = rig.start();
    assert_eq!(prior, row(panel, 0));
    window(&restarted, visit(&restarted));
    restarted
        .emit_for_test(visit(&req), Event::Failed("late".into()))
        .unwrap();
    tick(panel);
    assert!(panel.master_switch.is_active());
    assert!(!panel.history.group.is_visible());
    assert!(panel.history.list.row_at_index(0).is_none());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn missing_end_marks_incomplete_history_after_disconnect() {
    let (rig, req) = search();
    let panel = rig.panel();
    begin(&req, HIGH, 2);
    drop(req);
    crate::window::on_dsp_disconnect(&rig.ctx);
    assert!(
        panel
            .history
            .group
            .description()
            .unwrap()
            .contains("Incomplete")
    );
    let text = row(panel, 0).subtitle().unwrap();
    assert!(text.contains("interrupted") && text.contains("unavailable"));
    assert!(!panel.master_switch.is_active());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn clear_consumes_a_queued_opening_but_keeps_the_live_call() {
    let (rig, req) = search();
    let panel = rig.panel();
    burst(&req, LOW, 1);
    tick(panel);
    assert!(panel.history.group.is_visible());

    // An entire call and the next opening arrived between GTK polls.
    burst(&req, LOW, 2);
    let pending = begin(&req, HIGH, 3);
    call(&req, pending, Phase::Listening, false);
    panel.history.clear.emit_clicked();
    tick(panel);
    assert!(panel.history.list.row_at_index(0).is_none());
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.012500 MHz")
    );
    assert!(action(panel, "Hold").is_sensitive());

    end(&req, pending);
    tick(panel);
    assert!(!panel.history.group.is_visible());
    burst(&req, HIGH, 4);
    tick(panel);
    assert_eq!(row(panel, 0).title(), "150.012500 MHz");
    assert!(row(panel, 0).subtitle().unwrap().contains("1 call"));
    assert!(rig.rx.try_recv().is_err());
}
