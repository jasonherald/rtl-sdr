//! `StatusNotifierItem` tray-icon sidecar for sdr-rs.
//!
//! The blocking `ksni` API runs the D-Bus service on its own thread.
//! The GTK event loop only deals with synchronous channels. Linux-only.
//!
//! Communication is one-way: this crate sends [`TrayEvent`]s through
//! a `std::sync::mpsc::Sender`; the UI side bridges to its main loop
//! via `glib::idle_add_local` or a periodic timeout. The UI never
//! holds tray-side state. If [`spawn`] returns [`SpawnError`], callers
//! should fall back to "no tray, exit on window close" — the rest of
//! the app must work without us.

#![cfg(target_os = "linux")]

use std::sync::mpsc;

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};

mod icon;

/// Events the tray sends to the GTK UI thread.
#[derive(Debug, Clone, Copy)]
pub enum TrayEvent {
    Show,
    Hide,
    ToggleVisibility,
    Quit,
}

/// Errors returned by [`spawn`] when the tray cannot start.
#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    #[error("no StatusNotifierWatcher on session bus (likely missing AppIndicator extension)")]
    TrayWatcherUnavailable,
    #[error("tray spawn failed: {0}")]
    Other(String),
}

/// Owned handle to a running tray service. Drop or call [`shutdown`]
/// to stop the thread.
///
/// [`shutdown`]: TrayHandle::shutdown
pub struct TrayHandle {
    handle: Option<ksni::blocking::Handle<SdrTray>>,
}

impl std::fmt::Debug for TrayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayHandle")
            .field(
                "running",
                &self.handle.as_ref().is_some_and(|h| !h.is_closed()),
            )
            .finish()
    }
}

impl TrayHandle {
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown().wait();
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `ksni::Tray` implementation. Forwards user input to a `mpsc::Sender`
/// owned by the UI side, so this struct stays tiny and Send.
struct SdrTray {
    events: mpsc::Sender<TrayEvent>,
}

impl SdrTray {
    fn send(&self, event: TrayEvent) {
        if let Err(e) = self.events.send(event) {
            tracing::debug!("tray event receiver gone: {e}");
        }
    }
}

impl ksni::Tray for SdrTray {
    fn id(&self) -> String {
        "com.sdr.rs".to_string()
    }

    fn title(&self) -> String {
        "SDR-RS".to_string()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: String::new(),
            icon_pixmap: Vec::new(),
            title: "SDR-RS".to_string(),
            description: "Software-defined radio".to_string(),
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // Hand ksni every pre-baked size; the tray host picks the
        // closest match for its current draw context (HiDPI scaling,
        // accessibility large-icon mode, legacy 16 px tray slots).
        // Per #573.
        icon::current_icons()
            .into_iter()
            .map(|(width, height, data)| ksni::Icon {
                width,
                height,
                data,
            })
            .collect()
    }

    fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        self.send(TrayEvent::ToggleVisibility);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Show / Hide".to_string(),
                activate: Box::new(|tray: &mut Self, _xdg_token| {
                    tray.send(TrayEvent::ToggleVisibility);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".to_string(),
                activate: Box::new(|tray: &mut Self, _xdg_token| {
                    tray.send(TrayEvent::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Spawn the tray service.
///
/// Blocks the calling thread until tray registration succeeds or
/// fails. On success the returned `TrayHandle` owns a dedicated
/// `std::thread` that drives the tray's lifecycle; drop it (or call
/// [`TrayHandle::shutdown`]) to stop the tray.
///
/// # Errors
///
/// - `SpawnError::TrayWatcherUnavailable` if the session has no
///   `StatusNotifierWatcher` (typically missing `AppIndicator`
///   extension on GNOME, or no SNI host on minimal WMs).
/// - `SpawnError::Other` for everything else (D-Bus unreachable,
///   `WontShow`, etc.).
pub fn spawn(events: mpsc::Sender<TrayEvent>) -> Result<TrayHandle, SpawnError> {
    start_worker(move || SdrTray { events }.spawn())
}

fn start_worker(
    start: impl FnOnce() -> Result<ksni::blocking::Handle<SdrTray>, ksni::Error>
    + std::panic::UnwindSafe,
) -> Result<TrayHandle, SpawnError> {
    // ksni uses thread::spawn, which panics if the OS refuses a worker.
    // Keep that failure inside the optional tray so GTK can still start.
    std::panic::catch_unwind(start)
        .map_err(|_| SpawnError::Other("tray worker panicked during startup".to_string()))?
        .map(|handle| TrayHandle {
            handle: Some(handle),
        })
        .map_err(|error| match error {
            ksni::Error::Watcher(_) => SpawnError::TrayWatcherUnavailable,
            other => SpawnError::Other(other.to_string()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;

    #[test]
    fn worker_startup_panic_disables_only_the_tray() {
        let result = start_worker(|| std::panic::resume_unwind(Box::new("failed to spawn thread")));
        assert!(matches!(result, Err(SpawnError::Other(_))));
    }

    #[test]
    fn primary_click_and_menu_actions_reach_the_ui() {
        let (events, rx) = mpsc::channel();
        let mut tray = SdrTray { events };
        tray.activate(0, 0, None);
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::ToggleVisibility)));
        for item in tray.menu() {
            if let MenuItem::Standard(item) = item {
                (item.activate)(&mut tray, None);
            }
        }
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::ToggleVisibility)));
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::Quit)));
        assert!(rx.try_recv().is_err());
    }
}
