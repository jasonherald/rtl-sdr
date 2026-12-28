use super::*;
use crate::messages::{RangeProgress, RangeTones};
use sdr_dsp::tone_detect::{CtcssReading, CtcssTone};
use sdr_radio::af_chain::CtcssMode;

fn measurement(target: Target, hz: f32) -> RangeProgress {
    let reading = CtcssReading::Tone(CtcssTone::from_hz(hz).unwrap());
    let active_samples = 2 * u64::from(SAMPLE_RATE_HZ);
    RangeProgress {
        target,
        active_samples,
        last_open_sample: target.first_end_sample + active_samples,
        peak_if_dbfs: Some(-28.0),
        tones: RangeTones {
            latest: reading,
            observed: reading,
        },
    }
}

fn end(req: &RangeRequest, p: RangeProgress) {
    req.emit_for_test(
        p.target.visit,
        Event::HitEnded {
            target: p.target,
            active_samples: p.active_samples,
            last_open_sample: p.last_open_sample,
            end_sample: p.last_open_sample,
            peak_if_dbfs: p.peak_if_dbfs,
            tones: p.tones,
            interrupted: false,
        },
    )
    .unwrap();
}

fn choice(app: &Browser) -> Option<adw::SwitchRow> {
    find(&app.dialog(), &|row: &adw::SwitchRow| {
        row.title().contains("CTCSS")
    })
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn live_ctcss_is_optional_and_never_filters_the_search() {
    let mut app = Browser::new(None);
    let req = app.start();
    let panel = app.rig.panel();
    let id = history::begin(&req, HIGH, 1);
    call(&req, id, Phase::Listening, false);
    tick(panel);
    req.progress_for_test(measurement(id, 100.0));
    tick(panel);
    assert!(
        panel
            .active_channel_row
            .subtitle()
            .unwrap()
            .contains("CTCSS 100.0 Hz")
    );
    action(panel, "Bookmark").emit_clicked();
    let switch = choice(&app).unwrap();
    assert!(switch.title().contains("100.0 Hz"));
    assert!(!switch.is_active());
    app.save("Save").emit_clicked();
    assert_eq!(
        BookmarkStore::open(app.path()).borrow()[0].ctcss_mode,
        Some(CtcssMode::Off)
    );
    assert!(app.rig.rx.try_recv().is_err());
    assert!(panel.master_switch.is_active());
    app.stopped(&req, visit(&req));
    app.reload_first().emit_by_name::<()>("activated", &[]);
    assert!(
        app.rig
            .rx
            .try_iter()
            .any(|cmd| matches!(cmd, UiToDsp::SetCtcssMode(CtcssMode::Off)))
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_checks_for_conflicting_tones_before_the_next_paint() {
    let app = Browser::new(None);
    let req = app.start();
    let first = history::begin(&req, HIGH, 1);
    end(&req, measurement(first, 100.0));
    tick(app.rig.panel());
    let button = app.station(0);
    let next = history::begin(&req, HIGH, 5);
    end(&req, measurement(next, 123.0));
    button.emit_clicked();
    assert!(choice(&app).is_none());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn clear_preserves_current_tone_without_recreating_the_row() {
    let app = Browser::new(None);
    let req = app.start();
    let panel = app.rig.panel();
    let id = history::begin(&req, HIGH, 1);
    call(&req, id, Phase::Listening, false);
    tick(panel);
    req.progress_for_test(measurement(id, 100.0));
    tick(panel);
    assert!(
        panel
            .active_channel_row
            .subtitle()
            .unwrap()
            .contains("CTCSS")
    );
    panel.history.clear.emit_clicked();
    assert!(panel.history.list.row_at_index(0).is_none());
    assert!(
        panel
            .active_channel_row
            .subtitle()
            .unwrap()
            .contains("CTCSS 100.0 Hz")
    );
    action(panel, "Bookmark").emit_clicked();
    assert!(choice(&app).unwrap().title().contains("100.0 Hz"));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn identification_can_complete_after_clear_but_cannot_cross_calls() {
    let app = Browser::new(None);
    let req = app.start();
    let panel = app.rig.panel();
    let id = history::begin(&req, HIGH, 1);
    call(&req, id, Phase::Listening, false);
    tick(panel);
    panel.history.clear.emit_clicked();
    req.progress_for_test(measurement(id, 123.0));
    tick(panel);
    assert!(panel.history.list.row_at_index(0).is_none());
    assert!(
        panel
            .active_channel_row
            .subtitle()
            .unwrap()
            .contains("CTCSS 123.0 Hz")
    );
    end(&req, measurement(id, 123.0));
    let next = history::begin(&req, HIGH, 5);
    call(&req, next, Phase::Listening, false);
    req.progress_for_test(measurement(id, 123.0));
    tick(panel);
    assert_eq!(
        panel.active_channel_row.subtitle().as_deref(),
        Some("150.012500 MHz")
    );
    action(panel, "Bookmark").emit_clicked();
    assert!(choice(&app).is_none());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn chosen_ctcss_survives_stop_save_and_recall() {
    let mut app = Browser::new(None);
    let req = app.start();
    let id = history::begin(&req, HIGH, 1);
    end(&req, measurement(id, 151.4));
    tick(app.rig.panel());
    app.stopped(&req, visit(&req));
    app.station(0).emit_clicked();
    let switch = choice(&app).unwrap();
    assert!(switch.title().contains("151.4 Hz"));
    switch.set_active(true);
    app.save("Save").emit_clicked();
    assert!(app.rig.rx.try_recv().is_err());
    let mode = CtcssMode::Tone(151.4);
    assert_eq!(
        BookmarkStore::open(app.path()).borrow()[0].ctcss_mode,
        Some(mode)
    );
    app.reload_first().emit_by_name::<()>("activated", &[]);
    let recalled = app
        .rig
        .rx
        .try_iter()
        .find_map(|command| match command {
            UiToDsp::SetCtcssMode(m) => Some(m),
            _ => None,
        })
        .expect("recall restored tone mode");
    assert_eq!(recalled, mode);
    assert_normal_gate(recalled);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn mixed_ctcss_has_no_suggested_filter_even_if_progress_was_delayed() {
    let app = Browser::new(None);
    let req = app.start();
    let first = history::begin(&req, HIGH, 1);
    end(&req, measurement(first, 100.0));
    let next = history::begin(&req, HIGH, 5);
    end(&req, measurement(next, 123.0));
    req.progress_for_test(measurement(first, 100.0));
    tick(app.rig.panel());
    let row = app
        .rig
        .panel()
        .history
        .list
        .row_at_index(0)
        .unwrap()
        .downcast::<adw::ActionRow>()
        .unwrap();
    assert!(row.subtitle().unwrap().contains("Multiple CTCSS tones"));
    app.station(0).emit_clicked();
    assert!(choice(&app).is_none());
}

fn assert_normal_gate(mode: CtcssMode) {
    use sdr_dsp::tone_detect::{CTCSS_MIN_HITS, CTCSS_SAMPLE_RATE_HZ, CTCSS_WINDOW_SAMPLES};
    use sdr_radio::af_chain::AfChain;
    use sdr_types::Stereo;
    let rate = f64::from(CTCSS_SAMPLE_RATE_HZ);
    let mut chain = AfChain::new(rate, rate).unwrap();
    chain.set_ctcss_mode(mode).unwrap();
    let count = CTCSS_MIN_HITS * CTCSS_WINDOW_SAMPLES;
    let mut output = vec![Stereo::default(); count];
    for (hz, opens) in [(150.0, false), (151.4, true)] {
        let input: Vec<_> = (0_u32..)
            .take(count)
            .map(|i| {
                #[allow(clippy::cast_possible_truncation, reason = "unit sine")]
                let x = (std::f64::consts::TAU * hz * f64::from(i) / rate).sin() as f32;
                Stereo::new(x, x)
            })
            .collect();
        chain.process(&input, &mut output).unwrap();
        assert_eq!(chain.ctcss_sustained(), opens);
        assert_eq!(output.iter().any(|s| *s != Stereo::default()), opens);
    }
}
