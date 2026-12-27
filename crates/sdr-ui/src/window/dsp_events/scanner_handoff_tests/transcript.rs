use super::*;
use sdr_transcription::TranscriptionEvent;

fn simplex_visit() -> std::sync::Arc<sdr_transcription::TranscriptChannel> {
    std::sync::Arc::new(sdr_transcription::TranscriptChannel {
        name: "Simplex".into(),
        frequency_hz: HOP.into(),
        switched_at: std::time::UNIX_EPOCH,
    })
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn delayed_transcript_uses_its_visit_even_after_a_quiet_hop() {
    let (ctx, _rx) = scanning();
    let panel = sidebar::build_transcript_panel(&ctx.state.config);
    let buf = panel.text_view.buffer();
    let log = || buf.text(&buf.start_iter(), &buf.end_iter(), false);
    let (tx, results) = mpsc::channel();
    let mut render = crate::window::transcript::test_event_drain(&panel, results);
    let line = |channel, text: &str| {
        tx.send(TranscriptionEvent::Text {
            timestamp: "12:34:56".into(),
            text: text.into(),
            channel,
        })
        .unwrap();
    };
    handle_dsp_message(hop(HOP), &ctx);
    let first = Some(simplex_visit());
    line(first.clone(), "delayed");
    handle_dsp_message(named_hop(MANUAL, "Quiet"), &ctx);
    assert_eq!(ctx.state.center_frequency.get(), f64::from(MANUAL));
    assert!(render());
    let time = jiff::Timestamp::UNIX_EPOCH.to_zoned_datetime(jiff::tz::TimeZone::system());
    let marker = format!("─── {} · Simplex ───\n", time.strftime("%H:%M:%S"));
    assert_eq!(log().as_str(), format!("{marker}[12:34:56] delayed\n"));
    line(first.clone(), "same visit");
    assert!(render());
    assert_eq!(log().matches(&marker).count(), 1);
    buf.set_text("");
    line(first, "after clear");
    assert!(render());
    assert!(log().starts_with(&marker));
    handle_dsp_message(hop(HOP), &ctx);
    line(Some(simplex_visit()), "return");
    line(None, "manual");
    line(None, "manual again");
    assert!(render());
    assert_eq!(log().matches(&marker).count(), 2);
    assert!(log().ends_with("[12:34:56] return\n─── 12:34:56 · Manual reception ───\n[12:34:56] manual\n[12:34:56] manual again\n"));
    assert_eq!(log().matches("Manual reception").count(), 1);
    assert!(!log().contains("Quiet"));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn notices_and_session_failures_do_not_manufacture_manual_speech() {
    let (ctx, _rx) = scanning();
    let panel = sidebar::build_transcript_panel(&ctx.state.config);
    for error in [Some("model error"), None] {
        panel.enable_row.set_active(true);
        panel.model_row.set_sensitive(false);
        let buf = panel.text_view.buffer();
        buf.set_text("");
        let (tx, events) = mpsc::channel();
        let mut render = crate::window::transcript::test_event_drain(&panel, events);
        tx.send(TranscriptionEvent::Text {
            channel: Some(simplex_visit()),
            timestamp: "12:00:00".into(),
            text: "signal".into(),
        })
        .unwrap();
        tx.send(TranscriptionEvent::Notice {
            timestamp: "12:00:01".into(),
            text: "[transcription stopped]".into(),
        })
        .unwrap();
        if let Some(msg) = error {
            tx.send(TranscriptionEvent::Error(msg.into())).unwrap();
        }
        drop(tx);
        assert!(!render());
        assert!(!panel.enable_row.is_active());
        assert!(panel.model_row.is_sensitive());
        assert_eq!(
            panel.status_label.text().as_str(),
            error.unwrap_or("Transcription stopped unexpectedly")
        );
        let text = buf.text(&buf.start_iter(), &buf.end_iter(), false);
        assert!(text.ends_with("[12:00:00] signal\n[12:00:01] [transcription stopped]\n"));
        assert!(!text.contains("Manual reception"));
    }
}
