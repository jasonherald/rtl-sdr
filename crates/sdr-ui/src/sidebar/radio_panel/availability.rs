//! Which rows of the Radio panel are greyed out, and what they say about it.
//! Only this file sets the sensitivity and the caption of these rows, so the
//! mode and the lock on the squelch rows cannot undo each other.

use std::cell::Cell;

use libadwaita::prelude::*;

use super::RadioPanel;

/// Shown on the noise blanker while the mode does not allow it.
const NOT_IN_THIS_MODE: &str = "Not available in this mode";
/// Shown on the squelch in a mode without squelch. The row stays usable.
const SQUELCH_UNUSED: &str = "Not used in this mode · setting kept";

/// What the squelch rows have to tell.
#[derive(Default)]
pub(super) struct SquelchRowState {
    /// Why the rows are locked. This alone greys them out.
    lock: Cell<Option<&'static str>>,
    /// The main receiver's mode has no squelch. Only a note: cluster scans
    /// and Range Search gate their own channels by these rows in any mode.
    unused_by_mode: Cell<bool>,
}

impl SquelchRowState {
    /// The reason of the lock goes before the note on the mode.
    fn caption(&self) -> &'static str {
        let note = if self.unused_by_mode.get() {
            SQUELCH_UNUSED
        } else {
            ""
        };
        self.lock.get().unwrap_or(note)
    }
}

impl RadioPanel {
    /// Lock the squelch rows for `reason`, or lift that lock with `None`.
    pub(crate) fn set_squelch_lock(&self, reason: Option<&'static str>) {
        self.squelch_state.lock.set(reason);
        self.refresh_squelch_rows();
    }

    /// Grey out the noise blanker where `mode` does not allow it, and note on
    /// the squelch where `mode` has none. The switches keep their state: the
    /// engine holds the settings and applies them in the next mode that does.
    pub(super) fn apply_mode_availability(&self, mode: sdr_types::DemodMode) {
        // The lookups fail only where the mode itself cannot be set up.
        let squelch = sdr_radio::demod::squelch_allowed_for_mode(mode).unwrap_or(true);
        self.squelch_state.unused_by_mode.set(!squelch);
        self.refresh_squelch_rows();

        let blanker = sdr_radio::demod::nb_allowed_for_mode(mode).unwrap_or(true);
        self.noise_blanker_row.set_sensitive(blanker);
        self.nb_level_row.set_sensitive(blanker);
        let caption = if blanker { "" } else { NOT_IN_THIS_MODE };
        self.noise_blanker_row.set_subtitle(caption);
    }

    /// The caption lands on the first row only, so that the group does not
    /// say it three times.
    fn refresh_squelch_rows(&self) {
        let usable = self.squelch_state.lock.get().is_none();
        self.squelch_enabled_row.set_sensitive(usable);
        self.squelch_level_row.set_sensitive(usable);
        self.auto_squelch_row.set_sensitive(usable);
        self.squelch_enabled_row
            .set_subtitle(self.squelch_state.caption());
    }
}
