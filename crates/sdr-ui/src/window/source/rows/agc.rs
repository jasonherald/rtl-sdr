//! AGC-related source-panel rows: the tuner-gain/squelch mutex
//! helpers, the gain + AGC-type rows, and the AGC notify/restore
//! sequence. Split out of `window/source/rows.rs` per the Codacy
//! large-file gate (#846).

use gtk4::prelude::*;
use libadwaita::prelude::*;

use super::super::super::{AppState, Rc, SidebarPanels, UiToDsp, adw, sidebar};
use crate::messages::{AgcType, AirspyGain, DspToUi, GainEdit, GainEditId, GainOutcome};
use sidebar::source_panel as panel;

/// Subtitle text shown on AGC-mutexed rows in the grayed-out
/// state so the reason for the lock is inline — without it, an
/// insensitive row is easy to mistake for a bug rather than
/// intentional behavior.
pub(super) const AGC_MUTEX_SUBTITLE: &str = "Disabled while hardware AGC is on";

/// The rows an AGC type takes away from the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AgcLocks {
    /// The gain row. An RTL-SDR gain set while it is locked is saved, not sent.
    gain: bool,
    /// Squelch, squelch level and auto squelch.
    squelch: bool,
}

/// The one rule behind every lock in this file.
///
/// Tuner AGC sets the RF gain itself and levels the amplitude that the
/// squelch measures (#332). Software AGC does neither. It scales IQ after
/// the ADC and, in `IfChain`, after the squelch, so both stay with the user.
///
/// Whether Airspy hardware AGC upsets the squelch as RTL-SDR tuner AGC does
/// has not been measured. It keeps the lock until it has (#1100).
fn agc_locks(mode: AgcType) -> AgcLocks {
    let hardware = mode == AgcType::Hardware;
    AgcLocks {
        gain: hardware,
        squelch: hardware,
    }
}

/// What the gain row says under its title: why it is locked, or the
/// unit of the selected receiver's gain.
fn gain_caption(locked: bool, airspy: bool) -> &'static str {
    if locked {
        AGC_MUTEX_SUBTITLE
    } else if airspy {
        panel::AIRSPY_GAIN_CAPTION
    } else {
        panel::DB_GAIN_CAPTION
    }
}

fn apply_agc_gain_mutex(gain: &adw::SpinRow, locked: bool, airspy: bool) {
    gain.set_sensitive(!locked);
    gain.set_subtitle(gain_caption(locked, airspy));
}

/// Enforce the tuner AGC ↔ squelch mutual exclusion on the UI
/// side: when hardware AGC is on, the squelch controls (manual
/// enable, manual level, auto-squelch enable) become insensitive.
///
/// The mutex exists because RTL-SDR's hardware tuner AGC auto-
/// normalizes the IF signal amplitude — the tuner's internal
/// VGA pushes toward a target level regardless of actual RF
/// input. `PowerSquelch` reads mean IF amplitude and gates
/// against a threshold, so with AGC on every signal (including
/// noise on an empty channel) looks like "above threshold" and
/// the gate stays open. Users see this as "all static all the
/// time" the moment they enable AGC while squelch is on.
///
/// Same UX pattern as `apply_agc_gain_mutex`: gray the rows,
/// set a subtitle on the first row explaining why, restore
/// sensitivity when hardware AGC turns off. Both mutexes share the
/// `AGC_MUTEX_SUBTITLE` string so the explanation reads
/// identically across the panel.
pub(super) fn apply_agc_squelch_mutex(
    squelch_enabled_row: &adw::SwitchRow,
    squelch_level_row: &adw::SpinRow,
    auto_squelch_row: &adw::SwitchRow,
    locked: bool,
) {
    squelch_enabled_row.set_sensitive(!locked);
    squelch_level_row.set_sensitive(!locked);
    auto_squelch_row.set_sensitive(!locked);
    // Only one subtitle — the squelch-enabled row is the
    // "header" of this group in the Radio panel, so that's
    // where the explanation lands. The other two rows stay
    // grayed without extra text to avoid repeating the
    // message three times in a row.
    squelch_enabled_row.set_subtitle(if locked { AGC_MUTEX_SUBTITLE } else { "" });
}

const AGC_SUBTITLE: &str = "Automatic gain control";

pub(in crate::window::source) fn wire_gain_and_agc_rows(
    panels: &SidebarPanels,
    state: &Rc<AppState>,
    config: &std::sync::Arc<sdr_config::ConfigManager>,
) {
    panel::migrate_airspy_agc(config);
    state.send_dsp(UiToDsp::RestoreTunerGains {
        rtl_db: panel::load_source_rtl_gain_db(config),
        rtl_agc: panel::load_agc_type(config),
        airspy: panel::load_airspy_gain(config),
    });

    let source = &panels.source;
    let radio = &panels.radio;
    select_source(
        state,
        &source.gain_row,
        &source.agc_row,
        source.device_row.selected(),
    );
    if let Some(mode) = panel::agc_type_from_selected(source.agc_row.selected()) {
        apply_agc_mutexes(
            &source.gain_row,
            &radio.squelch_enabled_row,
            &radio.squelch_level_row,
            &radio.auto_squelch_row,
            agc_locks(mode),
            state.gain.airspy.get(),
        );
    }

    connect_gain_edits(panels, state);
}

fn connect_gain_edits(panels: &SidebarPanels, state: &Rc<AppState>) {
    let source = &panels.source;
    let radio = &panels.radio;
    let gain_state = Rc::clone(state);
    let agc = source.agc_row.downgrade();
    source.gain_row.connect_value_notify(move |row| {
        if !gain_state.gain.refreshing.get()
            && let Some(agc) = agc.upgrade()
        {
            change_gain(&gain_state, row, &agc);
        }
    });

    let state = Rc::clone(state);
    let gain = source.gain_row.clone();
    let enabled = radio.squelch_enabled_row.clone();
    let level = radio.squelch_level_row.clone();
    let auto = radio.auto_squelch_row.clone();
    source.agc_row.connect_selected_notify(move |row| {
        let Some(mode) = panel::agc_type_from_selected(row.selected()) else {
            return;
        };
        let airspy = state.gain.airspy.get();
        apply_agc_mutexes(&gain, &enabled, &level, &auto, agc_locks(mode), airspy);
        if state.gain.refreshing.get() {
            return;
        }
        if state.gain.airspy.get() {
            request(&state, row, GainEdit::Agc(mode));
        } else {
            let (hw, sw) = agc_flags(mode);
            state.send_dsp(UiToDsp::SetAgc(hw));
            state.send_dsp(UiToDsp::SetSoftwareAgc(sw));
            panel::save_agc_type(&state.config, mode);
        }
    });
}

/// A change of bounds can itself fire value notifications. The controller
/// already owns both preferences and applies the correct one before opening.
pub(super) fn select_source(
    state: &AppState,
    gain: &adw::SpinRow,
    agc: &adw::ComboRow,
    device: u32,
) {
    let airspy = device == panel::DEVICE_AIRSPY;
    state.gain.airspy.set(airspy);
    let (value, mode) = if airspy {
        let saved = panel::load_airspy_gain(&state.config);
        (f64::from(saved.step), saved.agc)
    } else {
        (
            panel::load_source_rtl_gain_db(&state.config),
            panel::load_agc_type(&state.config),
        )
    };
    state.gain.refreshing.set(true);
    panel::apply_device_gain_row(gain, device);
    gain.set_value(value);
    agc.set_selected(panel::selected_from_agc_type(mode));
    apply_agc_gain_mutex(gain, agc_locks(mode).gain, airspy);
    show_status(state, agc);
    state.gain.refreshing.set(false);
}

fn change_gain(state: &AppState, gain: &adw::SpinRow, agc: &adw::ComboRow) {
    let value = gain.value();
    if !state.gain.airspy.get() {
        panel::save_source_rtl_gain_db(&state.config, value);
        let editable =
            panel::agc_type_from_selected(agc.selected()).is_some_and(|mode| !agc_locks(mode).gain);
        if editable {
            state.send_dsp(UiToDsp::SetGain(value));
        }
        return;
    }
    // Normalize the actual adjustment as well as the displayed digits.
    if !value.is_finite() {
        return;
    }
    let step = value.round();
    if value.to_bits() != step.to_bits() {
        gain.set_value(step);
        return;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "integer inside the 0–21 adjustment"
    )]
    let step = step as u8;
    request(state, agc, GainEdit::Step(step));
}

pub(in crate::window) fn recall(state: &AppState, agc: &adw::ComboRow, profile: AirspyGain) {
    request(state, agc, GainEdit::Profile(profile));
}

fn request(state: &AppState, agc: &adw::ComboRow, edit: GainEdit) {
    let id = GainEditId(state.gain.edit_id.get().0.wrapping_add(1));
    state.gain.edit_id.set(id);
    show_status(state, agc);
    state.send_dsp(UiToDsp::SetAirspyGain { id, edit });
}

fn show_status(state: &AppState, agc: &adw::ComboRow) {
    let control = &state.gain;
    let airspy = control.airspy.get();
    agc.set_subtitle(if airspy && control.reopen_required.get() {
        "Gain unknown. Press Play to restore the saved setting."
    } else if airspy && control.last_reply.get() != control.edit_id.get() {
        "Applying Airspy gain…"
    } else {
        AGC_SUBTITLE
    });
}

pub(in crate::window) fn handle_event(
    state: &AppState,
    gain: &adw::SpinRow,
    agc: &adw::ComboRow,
    msg: DspToUi,
) {
    match msg {
        DspToUi::GainList { source_id, gains } if source_id == state.source_id.get() => {
            opened(state, gain, agc, &gains);
        }
        DspToUi::AirspyGainResult {
            id,
            gain: actual,
            outcome,
        } => {
            completed(state, gain, agc, id, actual, outcome);
        }
        _ => {}
    }
}

fn opened(state: &AppState, gain: &adw::SpinRow, agc: &adw::ComboRow, gains: &[f64]) {
    if let (Some(&min), Some(&max)) = (gains.first(), gains.last()) {
        state.gain.refreshing.set(true);
        gain.adjustment().set_lower(min);
        gain.adjustment().set_upper(max);
        state.gain.refreshing.set(false);
    }
    if state.gain.airspy.get() {
        state.gain.reopen_required.set(false);
        show_status(state, agc);
    }
}

fn completed(
    state: &AppState,
    gain: &adw::SpinRow,
    agc: &adw::ComboRow,
    id: GainEditId,
    actual: AirspyGain,
    outcome: GainOutcome,
) {
    let control = &state.gain;
    if id <= control.last_reply.get() || id > control.edit_id.get() {
        return;
    }
    control.last_reply.set(id);
    control
        .reopen_required
        .set(outcome == GainOutcome::ReopenRequired);
    if outcome == GainOutcome::Accepted {
        panel::save_airspy_gain(&state.config, actual);
    }
    if id != control.edit_id.get() || !control.airspy.get() {
        return;
    }
    control.refreshing.set(true);
    gain.set_value(f64::from(actual.step));
    agc.set_selected(panel::selected_from_agc_type(actual.agc));
    show_status(state, agc);
    control.refreshing.set(false);
}

/// Map an `AgcType` to the `(hardware, software)` flag pair the
/// controller expects. The engine treats the two as independent
/// flags; the UI is the policy layer that mutually excludes them —
/// exactly one is ever true. Pure — see `mod tests` below. Split
/// out of the notify-handler / restore-path duplication per CR
/// round 2 on #846.
fn agc_flags(agc_type: sidebar::source_panel::AgcType) -> (bool, bool) {
    match agc_type {
        sidebar::source_panel::AgcType::Off => (false, false),
        sidebar::source_panel::AgcType::Hardware => (true, false),
        sidebar::source_panel::AgcType::Software => (false, true),
    }
}

/// Apply both AGC mutexes (gain row + the three squelch rows) on
/// initial selection and subsequent updates.
fn apply_agc_mutexes(
    gain_row: &adw::SpinRow,
    squelch_enabled_row: &adw::SwitchRow,
    squelch_level_row: &adw::SpinRow,
    auto_squelch_row: &adw::SwitchRow,
    locks: AgcLocks,
    airspy: bool,
) {
    apply_agc_gain_mutex(gain_row, locks.gain, airspy);
    apply_agc_squelch_mutex(
        squelch_enabled_row,
        squelch_level_row,
        auto_squelch_row,
        locks.squelch,
    );
}

#[cfg(test)]
mod tests {
    use super::{AGC_MUTEX_SUBTITLE, AgcLocks, agc_flags, agc_locks, gain_caption};
    use crate::sidebar::source_panel::AgcType;

    /// The caption names the unit of the selected receiver's gain. A
    /// locked row says why it is locked, for either receiver.
    #[test]
    fn the_gain_caption_follows_the_selected_receiver() {
        const AIRSPY: bool = true;
        const OTHER: bool = false;
        assert_eq!(gain_caption(false, AIRSPY), "Linearity step");
        assert_eq!(gain_caption(false, OTHER), "dB");
        for receiver in [AIRSPY, OTHER] {
            assert_eq!(gain_caption(true, receiver), AGC_MUTEX_SUBTITLE);
        }
    }

    #[test]
    fn only_hardware_agc_locks_the_gain_and_squelch_rows() {
        let free = AgcLocks {
            gain: false,
            squelch: false,
        };
        let locked = AgcLocks {
            gain: true,
            squelch: true,
        };
        for (mode, expected) in [
            (AgcType::Off, free),
            (AgcType::Hardware, locked),
            (AgcType::Software, free),
        ] {
            assert_eq!(agc_locks(mode), expected, "{mode:?}");
        }
    }

    #[test]
    fn off_disables_both_flags() {
        assert_eq!(agc_flags(AgcType::Off), (false, false));
    }

    #[test]
    fn hardware_sets_only_the_hardware_flag() {
        assert_eq!(agc_flags(AgcType::Hardware), (true, false));
    }

    #[test]
    fn software_sets_only_the_software_flag() {
        assert_eq!(agc_flags(AgcType::Software), (false, true));
    }
}
