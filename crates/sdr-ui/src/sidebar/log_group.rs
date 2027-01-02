//! The app's log file in the General panel: the switch for the detailed
//! lines, and where the files are.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk4::gio;
use gtk4::glib;
use libadwaita as adw;
use libadwaita::prelude::*;
use sdr_config::ConfigManager;
use sdr_log::{LogControl, Trouble};

/// Config key for the detailed lines in the log file.
pub const KEY_LOG_DETAILED: &str = "log_detailed";

/// The place of the log files in the app's cache directory.
const LOG_DIR_NAME: &str = "logs";

/// How often the row asks whether there is a log file, while it can be seen.
const STATUS_INTERVAL: Duration = Duration::from_secs(2);

const BYTES_PER_MB: u64 = 1024 * 1024;

/// The log of this user, with the switch as it was saved. For the start of
/// the app, before there is a log: a config that cannot be read counts as
/// off here, and is reported when the app loads it.
#[must_use]
pub fn saved_log_control() -> LogControl {
    let dir = crate::user_dirs::cache()
        .join(crate::app::DIR_NAME)
        .join(LOG_DIR_NAME);
    LogControl::new(&dir, read_detailed(&crate::app::config_path()))
}

/// Reads only. Loading the config could also reset a corrupt one.
fn read_detailed(config_path: &Path) -> bool {
    std::fs::read(config_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|config| config.get(KEY_LOG_DETAILED)?.as_bool())
        .unwrap_or(false)
}

/// The rows of the log.
pub struct LogGroup {
    pub widget: adw::PreferencesGroup,
    pub detailed_row: adw::SwitchRow,
    pub files_row: adw::ActionRow,
}

/// Build the group for `log`, with the switch as it is in force.
#[must_use]
pub fn build_log_group(log: &LogControl, config: &Arc<ConfigManager>) -> LogGroup {
    let most_mb = u64::from(sdr_log::FILES) * sdr_log::FILE_BYTES / BYTES_PER_MB;
    let widget = adw::PreferencesGroup::builder()
        .title("Troubleshooting")
        .description(format!(
            "The app always keeps a log, for when something goes wrong. It takes {most_mb} MB at most"
        ))
        .build();
    let detailed_row = adw::SwitchRow::builder()
        .title("Detailed log")
        .subtitle("Also record levels, squelch and each step of a scan")
        .active(log.is_debug())
        .build();
    let files_row = adw::ActionRow::builder()
        .title("Log files")
        .subtitle(files_text(log.dir(), log.trouble()))
        .subtitle_selectable(true)
        .build();
    let open_button = gtk4::Button::builder()
        .icon_name("folder-open-symbolic")
        .valign(gtk4::Align::Center)
        .tooltip_text("Open folder")
        .css_classes(["flat"])
        .build();
    open_button.update_property(&[gtk4::accessible::Property::Label("Open the log folder")]);
    files_row.add_suffix(&open_button);
    widget.add(&detailed_row);
    widget.add(&files_row);

    connect_detailed(&detailed_row, log, config);
    let followed = log.clone();
    keep_subtitle(&files_row, move || {
        files_text(followed.dir(), followed.trouble())
    });
    let dir = log.dir().to_owned();
    open_button.connect_clicked(move |button| open_folder(button, &dir));
    LogGroup {
        widget,
        detailed_row,
        files_row,
    }
}

/// The change holds at once, and for the next start.
fn connect_detailed(row: &adw::SwitchRow, log: &LogControl, config: &Arc<ConfigManager>) {
    let log = log.clone();
    let config = Arc::clone(config);
    row.connect_active_notify(move |row| {
        let detailed = row.is_active();
        log.set_debug(detailed);
        config.write(|v| {
            v[KEY_LOG_DETAILED] = serde_json::json!(detailed);
        });
        tracing::info!(detailed, "log detail changed");
    });
}

/// The folder, and what is wrong if no log is written there.
fn files_text(dir: &Path, trouble: Option<Trouble>) -> glib::GString {
    let mut text = dir.to_string_lossy().into_owned();
    if let Some(trouble) = trouble {
        text = format!("{text}\nNo log is being written: {}", in_words(trouble));
    }
    glib::markup_escape_text(&text)
}

fn in_words(trouble: Trouble) -> &'static str {
    match trouble {
        Trouble::OtherCopy => "another copy of the app is using the log",
        Trouble::DiskFull => "the disk is full",
        Trouble::NotAllowed => "the app is not allowed to write to this folder",
        Trouble::InTheWay => "something else has the place of the log folder or of a log file",
        Trouble::Ended => "the log has stopped. Restart the app to get it back",
        Trouble::Other => "the disk reports an error",
    }
}

/// Keep the subtitle as `text` says while the row can be seen.
fn keep_subtitle(row: &adw::ActionRow, text: impl Fn() -> glib::GString + Clone + 'static) {
    let timer = Rc::new(RefCell::new(None::<glib::SourceId>));
    let running = Rc::clone(&timer);
    row.connect_map(move |row| {
        row.set_subtitle(&text());
        let (row, text) = (row.downgrade(), text.clone());
        let tick = glib::timeout_add_local(STATUS_INTERVAL, move || {
            let Some(row) = row.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // Else a selection in the text would be lost each time.
            let text = text();
            if row.subtitle().as_ref() != Some(&text) {
                row.set_subtitle(&text);
            }
            glib::ControlFlow::Continue
        });
        if let Some(before) = running.replace(Some(tick)) {
            before.remove();
        }
    });
    row.connect_unmap(move |_| {
        if let Some(tick) = timer.take() {
            tick.remove();
        }
    });
}

fn open_folder(button: &gtk4::Button, dir: &Path) {
    if !dir.is_dir() {
        tell(button, "There is no log folder yet");
        return;
    }
    let window = button.root().and_downcast::<gtk4::Window>();
    let launcher = gtk4::FileLauncher::new(Some(&gio::File::for_path(dir)));
    let button = button.downgrade();
    launcher.launch(window.as_ref(), gio::Cancellable::NONE, move |opened| {
        let Err(error) = opened else {
            return;
        };
        if error.matches(gtk4::DialogError::Dismissed) {
            return;
        }
        tracing::warn!(%error, "cannot open the log folder");
        if let Some(button) = button.upgrade() {
            tell(&button, "The log folder could not be opened");
        }
    });
}

/// Show a toast in the window that `widget` is in.
fn tell(widget: &impl IsA<gtk4::Widget>, text: &str) {
    let overlay = widget.ancestor(adw::ToastOverlay::static_type());
    if let Some(overlay) = overlay.and_downcast::<adw::ToastOverlay>() {
        overlay.add_toast(crate::viewer::plain_toast(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_switch_is_read_and_a_config_without_it_is_off() {
        let (_dir, path) = crate::test_util::test_output_path("config.json");
        assert!(!read_detailed(&path));
        for (text, detailed) in [
            (r#"{"log_detailed": true}"#, true),
            (r#"{"log_detailed": false}"#, false),
            (r#"{"log_detailed": "yes"}"#, false),
            ("{}", false),
            ("[]", false),
            ("{ broken", false),
        ] {
            std::fs::write(&path, text).expect("change the files");
            assert_eq!(read_detailed(&path), detailed, "{text}");
            // It stays for the app to load or to back up.
            assert_eq!(std::fs::read_to_string(&path).expect("a log file"), text);
        }
    }

    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn the_switch_starts_as_saved_and_a_change_holds_now_and_at_the_next_start() {
        adw::init().expect("initialize GTK");
        let (_dir, path) = crate::test_util::test_output_path("config.json");
        let defaults = serde_json::json!({});
        let config = Arc::new(ConfigManager::load(&path, &defaults).expect("load config"));
        let logs = Path::new("/a & b/logs");
        for before in [false, true] {
            let log = LogControl::new(logs, before);
            let group = build_log_group(&log, &config);
            assert_eq!(group.detailed_row.is_active(), before);
            assert_eq!(log.is_debug(), before);

            group.detailed_row.set_active(!before);
            assert_eq!(log.is_debug(), !before);
            config.save().expect("save config");
            assert_eq!(read_detailed(&path), !before);
        }
    }

    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn building_the_group_saves_nothing_and_shows_the_folder_and_the_limit() {
        adw::init().expect("initialize GTK");
        let config = Arc::new(ConfigManager::in_memory(&serde_json::json!({})));
        let log = LogControl::new(Path::new("/a & b/logs"), true);
        let group = build_log_group(&log, &config);
        assert!(config.read(|v| v.get(KEY_LOG_DETAILED).is_none()));
        let shown = group.files_row.subtitle().expect("a path");
        assert_eq!(shown, "/a &amp; b/logs");
        let text = group.widget.description().expect("a description");
        assert!(text.contains(" 256 MB "), "{text}");
    }

    #[test]
    fn a_log_that_is_not_written_says_why() {
        let dir = Path::new("/a & b");
        assert_eq!(files_text(dir, None), "/a &amp; b");
        let text = files_text(dir, Some(Trouble::DiskFull));
        assert_eq!(
            text,
            "/a &amp; b\nNo log is being written: the disk is full"
        );
    }

    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn the_row_follows_the_log_while_it_can_be_seen() {
        adw::init().expect("initialize GTK");
        let row = adw::ActionRow::new();
        let asked = Rc::new(std::cell::Cell::new(0));
        let count = Rc::clone(&asked);
        keep_subtitle(&row, move || {
            count.set(count.get() + 1);
            glib::GString::from(count.get().to_string())
        });
        let run = |time: Duration| {
            let context = glib::MainContext::default();
            let end = std::time::Instant::now() + time;
            while std::time::Instant::now() < end {
                context.iteration(false);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        assert_eq!(asked.get(), 0);
        let list = gtk4::ListBox::new();
        list.append(&row);
        let window = gtk4::Window::builder().child(&list).build();
        window.present();
        run(STATUS_INTERVAL * 3 / 2);
        let seen = asked.get();
        assert!((2..5).contains(&seen), "{seen}");
        assert_eq!(row.subtitle().expect("a text"), seen.to_string());
        window.set_visible(false);
        run(STATUS_INTERVAL * 3 / 2);
        assert_eq!(asked.get(), seen);
        window.destroy();
    }

    #[gtk4::test]
    #[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
    fn a_folder_that_is_missing_is_said_in_a_toast() {
        adw::init().expect("initialize GTK");
        let button = gtk4::Button::new();
        let overlay = adw::ToastOverlay::new();
        overlay.set_child(Some(&button));
        let children = || std::iter::successors(overlay.first_child(), WidgetExt::next_sibling);
        let before = children().count();
        open_folder(&button, Path::new("/there is no such folder"));
        assert_eq!(children().count(), before + 1);
    }
}
