//! The voice squelch that the user selected, kept while the selector shows
//! the one of the channel that the scanner is on.

use sdr_dsp::voice_squelch::VoiceSquelchMode;
use std::cell::Cell;

pub(crate) struct VoiceChoice {
    /// Written by the user's edits and by a bookmark recall, never by a hop.
    users: Cell<VoiceSquelchMode>,
    /// The selector shows a channel's own setting.
    overridden: Cell<bool>,
}

impl Default for VoiceChoice {
    fn default() -> Self {
        Self {
            users: Cell::new(VoiceSquelchMode::Off),
            overridden: Cell::new(false),
        }
    }
}

impl VoiceChoice {
    /// The user has set `mode`. The engine drops the override as well.
    pub(crate) fn select(&self, mode: VoiceSquelchMode) {
        self.users.set(mode);
        self.overridden.set(false);
    }

    /// What the selector has to show for a channel with this setting of its
    /// own. `None` leaves it as it is.
    ///
    /// Known limit: an edit can cross a hop that the engine has made and not
    /// yet reported here. The engine then runs the user's edit, while the
    /// selector shows the channel's setting until the next hop.
    pub(crate) fn on_channel(&self, own: Option<VoiceSquelchMode>) -> Option<VoiceSquelchMode> {
        let was_overridden = self.overridden.replace(own.is_some());
        own.or_else(|| was_overridden.then(|| self.users.get()))
    }
}
