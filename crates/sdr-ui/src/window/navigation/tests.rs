use super::*;
use crate::sidebar::navigation_panel::BookmarkChange;
use crate::sidebar::{bookmarks_panel::build_with_store, navigation_panel::BookmarkStore};
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use std::{cell::Cell, fs, sync::mpsc};

const SNR: VoiceSquelchMode = VoiceSquelchMode::Snr { threshold_db: 6.0 };
const SYLLABIC: VoiceSquelchMode = VoiceSquelchMode::Syllabic { threshold: 0.15 };
const FREQUENCY_HZ: u64 = 150_000_000;
const BANDWIDTH_HZ: f64 = 12_500.0;

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn bookmark_add_and_save_keep_the_live_station_until_storage_recovers() {
    adw::init().expect("GTK display");
    let dir = tempfile::tempdir().expect("temporary directory");
    let parent = dir.path().join("offline");
    let path = parent.join("bookmarks.json");
    let store = BookmarkStore::open(path.clone());
    fs::write(&parent, "blocked").expect("block bookmark directory");
    let overlay = adw::ToastOverlay::new();
    store.connect_overlay(&overlay);
    let mut panels = sidebar::build_panels();
    let name = &panels.navigation.name_entry;
    panels.bookmarks = Rc::new(build_with_store(name, Rc::clone(&store)));
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let (tx, _rx) = mpsc::channel();
    let state = AppState::new_shared(tx, config.into());
    wire_add_bookmark_button(&panels, &state);
    wire_save_bookmark_button(&panels, &state);
    let changes = Rc::new(Cell::new(0));
    let count = Rc::clone(&changes);
    panels.bookmarks.connect_mutated(move |change| {
        count.set(count.get() + usize::from(change == BookmarkChange::ReprojectScanner));
    });

    state.center_frequency.set(150_000_000.0);
    name.set_text("Dispatch");
    panels.navigation.add_button.emit_clicked();
    assert_eq!(store.borrow()[0].name, "Dispatch");
    let panel = &panels.bookmarks;
    let first = panel.bookmark_list.row_at_index(0).expect("new row");
    first.emit_by_name::<()>("activated", &[]);
    let save = || panel.on_save.borrow().as_ref().expect("save handler")();
    state.center_frequency.set(150_012_500.0);
    save();
    assert_eq!(store.borrow()[0].frequency, 150_012_500);
    assert_eq!(panel.active_bookmark.borrow().frequency, 150_012_500);
    assert!(!path.exists());

    fs::remove_file(parent).expect("restore storage");
    let ((), lines) = sdr_types::log_capture::capture("info", save);
    let saved = lines.iter().find(|line| line.message == "bookmark saved");
    let hz = saved.and_then(|line| line.field("freq_hz"));
    assert_eq!(hz, Some("150012500"), "{lines:?}");
    assert!(!format!("{lines:?}").contains("Dispatch"), "{lines:?}");
    let saved = BookmarkStore::open(path);
    assert_eq!(saved.borrow().len(), 1);
    assert_eq!(saved.borrow()[0].frequency, 150_012_500);
    assert_eq!(changes.get(), 3);
}

/// With the rows greyed out, by the mode or by a lock, a bookmark still sets
/// the switches, and each change reaches the engine from the row itself.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_bookmark_sets_the_switches_of_greyed_rows() {
    use sdr_types::DemodMode;
    adw::init().expect("GTK display");
    let panels = sidebar::build_panels();
    let radio = &panels.radio;
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let (tx, rx) = mpsc::channel();
    let state = AppState::new_shared(tx, config.into());
    let force_disable = Rc::new(crate::window::ScannerForceDisable {
        master_switch: panels.scanner.master_switch.downgrade(),
        toast_overlay: gtk4::glib::WeakRef::new(),
    });
    crate::window::radio::connect_radio_panel(&panels, &state, &force_disable);
    // RAW greys the noise blanker, the lock greys the squelches.
    radio.apply_demod_visibility(DemodMode::Raw);
    radio.set_squelch_lock(Some("locked"));
    let rows = [
        &radio.squelch_enabled_row,
        &radio.auto_squelch_row,
        &radio.noise_blanker_row,
    ];
    let mut bookmark =
        sidebar::navigation_panel::Bookmark::new("RAW", 1_000_000, DemodMode::Raw, 10_000.0);
    for on in [true, false] {
        bookmark.squelch_enabled = Some(on);
        bookmark.auto_squelch_enabled = Some(on);
        bookmark.nb_enabled = Some(on);
        let (gain, agc) = (&panels.source.gain_row, &panels.source.agc_row);
        let volume = gtk4::ScaleButton::builder().build();
        restore_bookmark_profile(&bookmark, &state, radio, gain, agc, &volume);
        for row in rows {
            assert!(!row.is_sensitive(), "{} greyed", row.title());
            assert_eq!(row.is_active(), on, "{}", row.title());
        }
        let mut sent = [0; 3];
        for msg in rx.try_iter() {
            match msg {
                UiToDsp::SetSquelchEnabled(v) if v == on => sent[0] += 1,
                UiToDsp::SetAutoSquelch(v) if v == on => sent[1] += 1,
                UiToDsp::SetNbEnabled(v) if v == on => sent[2] += 1,
                _ => {}
            }
        }
        // Once from the restore itself, once from the row's own handler.
        assert_eq!(sent, [2; 3], "squelch, auto-squelch, noise blanker {on}");
    }
}

/// Save Bookmark must not give a bookmark a voice squelch of its own just
/// because the selector stood at Off: that bookmark would switch the
/// user's voice squelch off whenever a scan lands on it.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_profile_captured_with_the_voice_squelch_off_has_none_of_its_own() {
    adw::init().expect("GTK display");
    let panels = sidebar::build_panels();
    let radio = &panels.radio;
    let captured = || {
        capture_tuning_profile(radio, &panels.source.gain_row, &panels.source.agc_row)
            .voice_squelch_mode
    };
    assert_eq!(captured(), None);

    let index = sidebar::radio_panel::RadioPanel::voice_squelch_index_from_mode(SNR);
    radio.voice_squelch_row.set_selected(index);
    radio.apply_voice_squelch_mode_ui(SNR);
    assert_eq!(captured(), Some(SNR));
}

/// Saving a bookmark again with the selector at Off takes a voice squelch
/// of its own away, a stored Off as well as a stored mode.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn saving_with_the_voice_squelch_off_removes_a_stored_one() {
    adw::init().expect("GTK display");
    let panels = sidebar::build_panels();
    let source = &panels.source;
    let profile = capture_tuning_profile(&panels.radio, &source.gain_row, &source.agc_row);
    for stored in [VoiceSquelchMode::Off, SNR] {
        let mode = sdr_types::DemodMode::Nfm;
        let mut bookmark =
            sidebar::navigation_panel::Bookmark::new("Net", FREQUENCY_HZ, mode, BANDWIDTH_HZ);
        bookmark.voice_squelch_mode = Some(stored);
        apply_profile_to_bookmark(&mut bookmark, FREQUENCY_HZ, mode, BANDWIDTH_HZ, &profile);
        assert_eq!(bookmark.voice_squelch_mode, None, "{stored:?}");
    }
}

/// A recall makes the bookmark's voice squelch the user's choice by itself.
/// No row handler is wired here, so no row can report the change: that is
/// what happens where the selector shows the recalled mode already and GTK
/// does not notify for it.
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn a_recalled_voice_squelch_is_the_users_choice_without_a_row_reporting_it() {
    adw::init().expect("GTK display");
    let panels = sidebar::build_panels();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let (tx, _rx) = mpsc::channel();
    let state = AppState::new_shared(tx, config.into());
    let mode = sdr_types::DemodMode::Nfm;
    let mut bookmark =
        sidebar::navigation_panel::Bookmark::new("Net", FREQUENCY_HZ, mode, BANDWIDTH_HZ);
    bookmark.voice_squelch_mode = Some(SNR);

    restore_bookmark_voice_squelch(&bookmark, &state, &panels.radio);

    // A channel with its own setting, then one without: the selector goes
    // back to the user's choice.
    let voice = &state.scanner_handoff.voice;
    assert_eq!(voice.on_channel(Some(SYLLABIC)), Some(SYLLABIC));
    assert_eq!(voice.on_channel(None), Some(SNR));
}
