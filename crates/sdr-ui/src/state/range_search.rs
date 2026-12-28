//! Control-side ownership of Range Search settings, independent of the
//! bookmark scanner and the lifetime of individual panel widgets.
use crate::viewer::plain_toast;
use gtk4::{gio, glib};
use libadwaita as adw;
use sdr_config::ConfigManager;
use sdr_config::range_search::{PreferencesError, RangePreferences};
use sdr_scanner::range::FrequencyGrid;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) mod history;

/// The complete receiver input for this grid. No hardware state or bookmarks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub grid: FrequencyGrid,
    pub lockouts: BTreeSet<u64>,
}

/// Only explicit operator decisions enter configuration. Skip and Hold
/// belong entirely to the active session.
#[derive(Clone, Copy, Debug)]
pub enum Edit {
    Select(FrequencyGrid),
    Lockout(FrequencyGrid, u64),
    Unlock(FrequencyGrid, u64),
    Clear(FrequencyGrid),
}

/// Receiver ownership and display state outlive individual sidebar widgets.
pub(crate) struct Live {
    pub resumed_from: Option<u64>,
    pub parked_hz: u64,
    pub id: u64,
    pub source: crate::messages::SourceSelectionId,
    pub grid: FrequencyGrid,
    pub events: crate::messages::RangeEvents,
    pub window: Option<Window>,
    pub status: Option<sdr_scanner::range::sweep::Status>,
    /// Keep the confirmed call independent of Clear history.
    pub confirmed: Option<(sdr_scanner::range::sweep::Target, history::Station)>,
    pub stopping: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub visit: sdr_scanner::range::sweep::Visit,
    pub total: usize,
    pub center_hz: u64,
    pub first_hz: u64,
    pub last_hz: u64,
}

/// Identity of a search interrupted by an automatic satellite pass.
/// Only the same session, receiver and grid may request one fresh Start.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Interrupted {
    pub parked_hz: u64,
    pub session: u64,
    pub source: crate::messages::SourceSelectionId,
    pub grid: FrequencyGrid,
}

pub struct RangeSearch {
    pub(crate) history: RefCell<history::History>,
    pub(crate) after_pass: Cell<Option<Interrupted>>,
    pub(crate) live: RefCell<Option<Live>>,
    pub(crate) selected: Cell<bool>,
    pub(crate) generation: Cell<u64>,
    pub(crate) last_session: Cell<u64>,
    config: Arc<ConfigManager>,
    // Retain the original load error for both preview and subsequent edits.
    prefs: RefCell<Result<RangePreferences, Rc<PreferencesError>>>,
    overlay: glib::WeakRef<adw::ToastOverlay>,
    notice: glib::WeakRef<adw::Toast>,
    revision: Cell<u64>,
}

impl RangeSearch {
    pub(super) fn load(config: Arc<ConfigManager>) -> Rc<Self> {
        Rc::new(Self {
            history: RefCell::default(),
            after_pass: Cell::default(),
            live: RefCell::default(),
            selected: Cell::default(),
            generation: Cell::default(),
            last_session: Cell::default(),
            prefs: RefCell::new(config.range_search().map_err(Rc::new)),
            config,
            overlay: glib::WeakRef::new(),
            notice: glib::WeakRef::new(),
            revision: Cell::new(0),
        })
    }

    pub(crate) fn interrupted(&self) -> Option<Interrupted> {
        let live = self.live.borrow();
        let search = live.as_ref().filter(|s| !s.stopping)?;
        Some(Interrupted {
            session: search.id,
            parked_hz: search.parked_hz,
            source: search.source,
            grid: search.grid,
        })
    }

    pub(crate) fn attach(self: &Rc<Self>, overlay: &adw::ToastOverlay) {
        self.overlay.set(Some(overlay));
        if let Err(error) = &*self.prefs.borrow() {
            overlay.add_toast(plain_toast(&format!(
                "Cannot restore Range Search. {error}"
            )));
        }
    }

    /// Fetch the startup or current selection for receiver preflight. An
    /// absent or unreadable section never supplies a default search.
    pub fn selection(&self) -> Option<Selection> {
        let prefs = self.prefs.borrow();
        let saved = prefs.as_ref().ok()?;
        Some(Selection {
            grid: saved.grid()?,
            lockouts: saved.lockouts().clone(),
        })
    }

    pub(crate) fn preview(&self, grid: FrequencyGrid) -> Result<Selection, Rc<PreferencesError>> {
        let prefs = self.prefs.borrow();
        let saved = prefs.as_ref().map_err(Rc::clone)?;
        Ok(Selection {
            grid,
            lockouts: saved.lockouts_for(Some(grid)).clone(),
        })
    }

    pub fn unsaved(&self) -> bool {
        self.prefs
            .borrow()
            .as_ref()
            .is_ok_and(RangePreferences::unsaved)
    }

    /// After session and target acceptance, publish the new snapshot to
    /// the receiver owner before scheduling disk I/O. A failed save must
    /// never re-enable a frequency during the current search.
    pub fn apply(
        self: &Rc<Self>,
        edit: Edit,
        update: impl FnOnce(Selection),
    ) -> Result<(), Rc<PreferencesError>> {
        {
            let mut prefs = self.prefs.borrow_mut();
            let saved = prefs.as_mut().map_err(|error| Rc::clone(error))?;
            match edit {
                Edit::Select(grid) => saved.select(grid),
                Edit::Lockout(grid, _) | Edit::Unlock(grid, _) | Edit::Clear(grid)
                    if saved.grid() != Some(grid) =>
                {
                    return Err(PreferencesError::Conflict.into());
                }
                Edit::Lockout(_, hz) => {
                    saved.lock_out(hz)?;
                }
                Edit::Unlock(_, hz) => {
                    saved.unlock(hz)?;
                }
                Edit::Clear(_) => {
                    saved.clear_current_lockouts();
                }
            }
        }
        update(self.selection().ok_or(PreferencesError::NoGrid)?);
        self.save();
        Ok(())
    }

    fn save(self: &Rc<Self>) {
        if !self.unsaved() {
            return;
        }
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        let work = {
            let mut prefs = self.prefs.borrow_mut();
            let Ok(saved) = prefs.as_mut() else { return };
            saved.prepare_save(Arc::clone(&self.config))
        };
        let task = match work {
            Ok(task) => task,
            Err(error) => return self.failed(&error.to_string()),
        };
        let weak = Rc::downgrade(self);
        glib::MainContext::ref_thread_default().spawn_local(async move {
            let result = gio::spawn_blocking(task).await;
            let Some(state) = weak.upgrade().filter(|s| s.revision.get() == revision) else {
                return;
            };
            match result {
                Ok(Ok(())) => state.dismiss(),
                Ok(Err(error)) => state.failed(&error.to_string()),
                Err(_) => state.failed("The settings worker stopped"),
            }
        });
    }

    fn dismiss(&self) {
        if let Some(old) = self.notice.upgrade() {
            old.dismiss();
            self.notice.set(None);
        }
    }

    fn failed(self: &Rc<Self>, reason: &str) {
        tracing::warn!(reason, "Range Search settings were not saved");
        self.dismiss();
        let Some(overlay) = self.overlay.upgrade() else {
            return;
        };
        let toast = plain_toast(&format!("Unsaved Range Search changes. {reason}"));
        toast.set_timeout(0);
        toast.set_button_label(Some("Retry save"));
        let weak = Rc::downgrade(self);
        toast.connect_button_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.save();
            }
        });
        self.notice.set(Some(&toast));
        overlay.add_toast(toast);
    }
}

#[cfg(test)]
mod tests;
