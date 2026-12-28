//! Exercise real Range Search actions against a temporary bookmark file.
use super::*;

mod tones;
use crate::sidebar::{
    bookmarks_panel::build_with_store,
    navigation_panel::{Bookmark, BookmarkStore},
};
use std::{fs, path::PathBuf};

const SPACING_HZ: u64 = 12_500;
const HIGH: u64 = LOW + SPACING_HZ;
const BELOW: u64 = LOW - SPACING_HZ;

struct Browser {
    rig: Rig,
    panels: sidebar::SidebarPanels,
    host: adw::Window,
    dir: tempfile::TempDir,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.host.close();
    }
}

impl Browser {
    fn new(original: Option<&[u8]>) -> Self {
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/bookmarks.json");
        if let Some(data) = original {
            fs::create_dir(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
        }
        let (tune, rx) = test_support::receiver();
        let mut panels = sidebar::build_panels();
        panels.bookmarks = Rc::new(build_with_store(
            &panels.navigation.name_entry,
            BookmarkStore::open(path),
        ));
        crate::window::wire_bookmark_mutation_refresh(&panels, &tune, &tune.state.config);
        let overlay = adw::ToastOverlay::new();
        crate::window::scanner::connect_scanner_panel(
            &panels,
            &tune.state,
            &tune.state.config,
            &tune.spectrum_handle,
            &overlay,
        );
        tune.state.is_running.set(true);
        panels.scanner.mode_row.set_selected(MODE_RANGE);
        let rig = Rig {
            ctx: test_support::dispatcher(tune, &panels),
            rx,
        };
        let host = adw::Window::new();
        overlay.set_child(Some(&panels.scanner.widget));
        host.set_content(Some(&overlay));
        host.present();
        Self {
            rig,
            panels,
            host,
            dir,
        }
    }

    fn reload_first(&mut self) -> gtk4::ListBoxRow {
        let ctx = &self.rig.ctx;
        let panels = &mut self.panels;
        panels.bookmarks = Rc::new(build_with_store(
            &panels.navigation.name_entry,
            BookmarkStore::open(self.dir.path().join("config/bookmarks.json")),
        ));
        crate::window::navigation::connect_navigation_panel(
            panels,
            &ctx.tune_ctx,
            &ctx.volume_button,
        );
        panels.bookmarks.bookmark_list.row_at_index(0).unwrap()
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("config/bookmarks.json")
    }

    fn start(&self) -> Box<RangeRequest> {
        let panel = self.rig.panel();
        panel.range.lower.set_text("149.9875");
        panel.range.upper.set_text("150.175");
        self.rig.until(|| panel.master_switch.is_sensitive());
        let req = self.rig.start();
        // The reported tuner, displayed window, parked dial and hit differ.
        req.emit_for_test(
            visit(&req),
            Event::Window {
                center_hz: LOW,
                tuner_hz: 270_000_000,
                total: 2,
                first_hz: BELOW,
                last_hz: LOW + 50_000,
                effective_rate_hz: f64::from(SAMPLE_RATE_HZ),
            },
        )
        .unwrap();
        req
    }

    fn dialog(&self) -> adw::Dialog {
        self.host.visible_dialog().expect("bookmark dialog")
    }

    fn save(&self, label: &str) -> gtk4::Button {
        find(&self.dialog(), &|b: &gtk4::Button| {
            b.label().as_deref() == Some(label)
        })
        .unwrap()
    }

    fn name(&self) -> adw::EntryRow {
        find(&self.dialog(), &|_: &adw::EntryRow| true).unwrap()
    }

    fn station(&self, index: i32) -> gtk4::Button {
        let row = self.rig.panel().history.list.row_at_index(index).unwrap();
        find(&row, &|b: &gtk4::Button| {
            b.icon_name().as_deref() == Some("bookmark-new-symbolic")
        })
        .unwrap()
    }

    fn shows(&self, text: &str) -> bool {
        find(&self.dialog(), &|l: &gtk4::Label| {
            l.is_visible() && l.text().contains(text)
        })
        .is_some()
    }

    fn stopped(&self, req: &RangeRequest, latest: Visit) {
        toggle_scanner(&self.rig.panel().master_switch);
        self.rig.command(Command::Stop {
            session: req.session,
        });
        req.emit_for_test(latest, Event::Stopped).unwrap();
        tick(self.rig.panel());
        self.rig
            .until(|| self.rig.panel().master_switch.is_sensitive());
    }
}

fn find<T: IsA<gtk4::Widget>>(
    root: &impl IsA<gtk4::Widget>,
    matches: &impl Fn(&T) -> bool,
) -> Option<T> {
    let widget = root.as_ref();
    if let Some(found) = widget.downcast_ref::<T>()
        && matches(found)
    {
        return Some(found.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = find(&widget, matches) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn live_bookmark_survives_clear_and_a_hop_without_touching_reception() {
    let app = Browser::new(None);
    let rig = &app.rig;
    let req = app.start();
    let t = history::begin(&req, HIGH, 1);
    call(&req, t, Phase::Listening, false);
    tick(rig.panel());
    rig.panel().history.clear.emit_clicked();
    let old = action(rig.panel(), "Bookmark");
    old.emit_clicked();
    assert_eq!(app.name().text(), "150.012500 MHz");
    assert!(app.shows("150.012500 MHz"));
    history::end(&req, t);
    let next = Visit {
        serial: 1,
        window: 1,
        ..visit(&req)
    };
    window(&req, next);
    tick(rig.panel());
    let before = rig.ctx.spectrum_handle.scanner_axis_lock().unwrap();
    let save = app.save("Save");
    save.emit_clicked();
    save.emit_clicked();
    assert_eq!(
        rig.ctx
            .spectrum_handle
            .scanner_axis_lock()
            .unwrap()
            .active_channel_hz,
        before.active_channel_hz
    );
    assert!(rig.panel().master_switch.is_active());
    assert!(rig.rx.try_recv().is_err());
    let loaded = BookmarkStore::open(app.path());
    let entries = loaded.borrow();
    assert_eq!(entries.len(), 1);
    let mut expected = Bookmark::new("150.012500 MHz", HIGH, DemodMode::Nfm, 12_500.0);
    expected.ctcss_mode = Some(sdr_radio::af_chain::CtcssMode::Off);
    assert_eq!(
        serde_json::to_value(&entries[0]).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    let list = &app.panels.bookmarks.bookmark_list;
    assert!(list.row_at_index(0).is_some() && list.row_at_index(1).is_none());
    let active = app.panels.bookmarks.active_bookmark.borrow();
    assert_eq!(active.name, "");
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_after_stop_reloads_and_recalls_the_selected_discovery() {
    let mut app = Browser::new(None);
    app.rig.panel().range.bandwidth.set_text("10");
    let req = app.start();
    history::burst(&req, HIGH, 1);
    history::burst(&req, LOW, 2);
    tick(app.rig.panel());
    app.stopped(&req, visit(&req));
    let high = app.station(1);
    high.emit_clicked();
    app.save("Save").emit_clicked();
    assert!(app.rig.rx.try_recv().is_err());

    let row = app.reload_first();
    let ctx = &app.rig.ctx;
    let displayed = row.downcast_ref::<adw::ActionRow>().unwrap().subtitle();
    assert_eq!(displayed.as_deref(), Some("NFM 150.012500 MHz"));
    row.emit_by_name::<()>("activated", &[]);
    assert_eq!(ctx.state.demod_mode.get(), DemodMode::Nfm);
    assert_eq!(
        crate::header::demod_selector::index_to_demod_mode(ctx.demod_dropdown.selected()),
        Some(DemodMode::Nfm)
    );
    let mut commands = app.rig.rx.try_iter();
    assert!(matches!(
        commands.next(),
        Some(UiToDsp::Tune {
            freq_hz: 150_012_500.0,
            ..
        })
    ));
    assert!(commands.any(|c| matches!(c, UiToDsp::SetBandwidth(10_000.0))));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn discovery_bookmark_follows_the_row_across_sort_while_another_channel_is_live() {
    let app = Browser::new(None);
    let rig = &app.rig;
    let panel = rig.panel();
    let req = app.start();
    history::burst(&req, BELOW, 1);
    req.emit_for_test(visit(&req), Event::LockedOut(LOW))
        .unwrap();
    let owner = history::begin(&req, HIGH, 2);
    call(&req, owner, Phase::Waiting, true);
    tick(panel);
    let selection = rig.ctx.state.range_search.selection().unwrap();
    assert!(selection.lockouts.contains(&LOW));
    let row = panel.history.list.row_at_index(1).unwrap();
    panel.history.list.select_row(Some(&row));
    let chosen = app.station(1);
    panel.history.sort.set_selected(1);
    assert_eq!(chosen, app.station(0));
    chosen.emit_clicked();
    assert_eq!(app.name().text(), "149.987500 MHz");
    panel.history.sort.set_selected(0);
    panel
        .history
        .list
        .select_row(panel.history.list.row_at_index(0).as_ref());
    call(&req, owner, Phase::Listening, true);
    tick(panel);
    app.save("Save").emit_clicked();

    let saved = BookmarkStore::open(app.path());
    assert_eq!(saved.borrow()[0].frequency, BELOW);
    let range = &rig.ctx.state.range_search;
    assert_eq!(range.selection().unwrap(), selection);
    assert_eq!(
        range
            .live
            .borrow()
            .as_ref()
            .unwrap()
            .status
            .unwrap()
            .owner(),
        Some(owner)
    );
    assert!(panel.master_switch.is_active());
    assert!(action(panel, "Resume").is_sensitive());
    assert!(rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_requires_a_distinct_name_and_preserves_existing_profiles() {
    let mut primary = Bookmark::new("Fire & EMS", HIGH, DemodMode::Am, 8_000.0);
    primary.priority = 1;
    primary.scan_enabled = true;
    primary.gain = Some(18.0);
    let other = Bookmark::new("Dispatch", HIGH, DemodMode::Nfm, 10_000.0);
    let original = serde_json::to_vec(&[primary, other]).unwrap();
    let app = Browser::new(Some(&original));
    let req = app.start();
    history::burst(&req, HIGH, 1);
    tick(app.rig.panel());
    let icon = app.station(0);
    icon.emit_clicked();
    icon.emit_clicked();
    assert_eq!(app.host.dialogs().n_items(), 1);
    assert!(app.shows("Fire & EMS (AM) and 1 more"));
    let save = app.save("Save separately");
    assert!(!save.is_sensitive());
    app.name().set_text(" dispatch ");
    save.emit_clicked();
    assert!(app.shows("different bookmark name"));
    assert_eq!(fs::read(app.path()).unwrap(), original);
    app.name().set_text(" East & West ");
    save.emit_clicked();
    save.emit_clicked();
    let saved = BookmarkStore::open(app.path());
    let items = saved.borrow();
    assert_eq!(items.len(), 3);
    assert_eq!(serde_json::to_vec(&items[..2]).unwrap(), original);
    assert_eq!(items[2].name, "East & West");
    assert!(!items[2].scan_enabled && items[2].priority == 0);
    assert!(app.rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn failed_discovery_bookmark_can_retry_after_the_call_ends() {
    let prior = Bookmark::new("Earlier", LOW, DemodMode::Am, 8_000.0);
    let original = serde_json::to_vec(&[prior]).unwrap();
    let app = Browser::new(Some(&original));
    let notifications = Rc::new(std::cell::RefCell::new(Vec::new()));
    let observer = Rc::clone(&notifications);
    app.panels
        .bookmarks
        .connect_mutated(move |change| observer.borrow_mut().push(change));
    let req = app.start();
    let call_id = history::begin(&req, HIGH, 1);
    call(&req, call_id, Phase::Listening, false);
    tick(app.rig.panel());
    action(app.rig.panel(), "Bookmark").emit_clicked();
    let folder = app.dir.path().join("config");
    let offline = app.dir.path().join("offline");
    fs::rename(&folder, &offline).unwrap();
    fs::write(&folder, "blocked").unwrap();
    let save = app.save("Save");
    save.emit_clicked();
    assert!(app.shows("Could not save bookmark"));
    assert!(notifications.borrow().is_empty());
    assert_eq!(app.panels.bookmarks.bookmarks.borrow().len(), 1);
    assert_eq!(fs::read(offline.join("bookmarks.json")).unwrap(), original);
    history::end(&req, call_id);
    tick(app.rig.panel());
    fs::remove_file(folder.as_path()).unwrap();
    fs::rename(&offline, &folder).unwrap();
    save.emit_clicked();
    let saved = BookmarkStore::open(app.path());
    assert_eq!(
        notifications.borrow().as_slice(),
        &[sidebar::navigation_panel::BookmarkChange::ListOnly]
    );
    assert_eq!(saved.borrow().len(), 2);
    assert_eq!(saved.borrow()[1].frequency, HIGH);
    assert!(app.rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_rejects_an_unreadable_store_and_retains_the_discovery() {
    let original = b"[broken";
    let app = Browser::new(Some(original));
    let req = app.start();
    history::burst(&req, HIGH, 1);
    tick(app.rig.panel());
    app.station(0).emit_clicked();
    app.save("Save").emit_clicked();
    assert!(app.shows("Could not load bookmarks"));
    assert_eq!(app.name().text(), "150.012500 MHz");
    assert_eq!(fs::read(app.path()).unwrap(), original);
    assert!(app.panels.bookmarks.bookmarks.borrow().is_empty());
    assert!(app.rig.rx.try_recv().is_err());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_requires_a_confirmed_owner_and_ignores_retired_buttons() {
    let app = Browser::new(None);
    let req = app.start();
    let panel = app.rig.panel();
    let visible = || {
        find(&panel.range.actions, &|b: &gtk4::Button| {
            b.label().as_deref() == Some("Bookmark")
        })
        .is_some()
    };
    let unconfirmed = Target {
        visit: visit(&req),
        frequency_hz: LOW,
        first_end_sample: 1,
    };
    call(&req, unconfirmed, Phase::Listening, false);
    tick(panel);
    assert!(!visible());
    let target = history::begin(&req, HIGH, 1);
    call(&req, target, Phase::Waiting, true);
    tick(panel);
    let live = action(panel, "Bookmark");
    let row = app.station(0);
    history::end(&req, target);
    call(&req, target, Phase::HeldQuiet, true);
    tick(panel);
    assert!(!visible());
    panel.history.clear.emit_clicked();
    live.emit_clicked();
    row.emit_clicked();
    assert!(app.host.visible_dialog().is_none());
    assert!(!app.path().exists());
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_rechecks_the_store_before_committing_a_pending_name() {
    let app = Browser::new(None);
    let req = app.start();
    history::burst(&req, HIGH, 1);
    tick(app.rig.panel());
    app.station(0).emit_clicked();
    let save = app.save("Save");
    let prior = Bookmark::new("Since opening", HIGH, DemodMode::Am, 8_000.0);
    let store = &app.panels.bookmarks.bookmarks;
    store.append_saved(vec![prior]).unwrap();
    save.emit_clicked();
    assert!(app.shows("Since opening (AM)"));
    assert!(!app.save("Save separately").is_sensitive());
    assert_eq!(store.borrow().len(), 1);
    assert_eq!(BookmarkStore::open(app.path()).borrow().len(), 1);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_row_displays_name_and_subtitle_as_literal_text() {
    let mut station = Bookmark::new("Fire & <b>EMS</b>", HIGH, DemodMode::Nfm, 10_000.0);
    // Mode text also comes from the bookmark file and appears in the subtitle.
    station.demod_mode = "<i>NFM</i>".into();
    let original = serde_json::to_vec(&[station]).unwrap();
    let app = Browser::new(Some(&original));
    let row = app.panels.bookmarks.bookmark_list.row_at_index(0).unwrap();
    for expected in ["Fire & <b>EMS</b>", "<i>NFM</i> 150.012500 MHz"] {
        let label = find(&row, &|l: &gtk4::Label| l.text() == expected);
        assert!(
            label.is_some_and(|l| !l.uses_markup()),
            "missing literal bookmark label {expected}"
        );
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn empty_bookmark_search_can_hold_skip_lock_save_and_restart() {
    let app = Browser::new(None);
    let rig = &app.rig;
    let panel = rig.panel();
    assert!(app.panels.bookmarks.bookmarks.borrow().is_empty());
    rig.ready("150.1875");
    let req = rig.start();
    assert_eq!(req.prepared_windows_for_test().unwrap().len(), 2);
    window(&req, visit(&req));
    let station = history::begin(&req, HIGH, 1);
    call(&req, station, Phase::Listening, false);
    tick(panel);
    action(panel, "Hold").emit_clicked();
    rig.command(Command::Hold(station));
    call(&req, station, Phase::HeldQuiet, true);
    call(&req, station, Phase::Listening, true);
    tick(panel);
    action(panel, "Skip").emit_clicked();
    rig.command(Command::Skip(station));
    history::end(&req, station);
    let nuisance = history::begin(&req, HIGH + SPACING_HZ, 2);
    call(&req, nuisance, Phase::Listening, false);
    tick(panel);
    action(panel, "Lock out").emit_clicked();
    rig.command(Command::Lockout(nuisance));
    history::end(&req, nuisance);
    req.emit_for_test(visit(&req), Event::LockedOut(nuisance.frequency_hz))
        .unwrap();
    let latest = Visit {
        window: 1,
        serial: 1,
        ..visit(&req)
    };
    window(&req, latest);
    tick(panel);
    app.stopped(&req, latest);
    app.station(1).emit_clicked();
    assert_eq!(app.name().text(), "150.012500 MHz");
    app.save("Save").emit_clicked();
    let next = rig.start();
    assert!(next.session > req.session);
    assert!(next.locked.iter().copied().eq([nuisance.frequency_hz]));
    let saved = BookmarkStore::open(app.path());
    let list = saved.borrow();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].frequency, HIGH);
    assert!(!list[0].scan_enabled);
}
