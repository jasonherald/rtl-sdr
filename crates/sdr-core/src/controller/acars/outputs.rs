//! The `SetAcars*` commands of the two outputs: the JSONL file and the
//! network feed.

use crate::controller::{ACARS_NETWORK_DEFAULT_ADDR, DspState, DspToUi, mpsc};

/// Resolve a JSONL path string. Empty ⇒ default
/// `~/sdr-recordings/acars.jsonl`. A leading `~/` (or just
/// `~`) is expanded to the user's home directory so the
/// documented default — which is what users will copy from
/// the placeholder text in the entry row — round-trips
/// without targeting a literal `~` directory. CR round 4 on
/// PR #595.
fn resolve_jsonl_path(path: &str) -> std::path::PathBuf {
    let home = || dirs_next::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    if path.is_empty() {
        return home().join("sdr-recordings").join("acars.jsonl");
    }
    if path == "~" {
        return home();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home().join(rest);
    }
    std::path::PathBuf::from(path)
}

/// Acquire the ACARS writer config write lock, recovering from
/// poisoning rather than panicking. A poisoned lock means the
/// writer thread previously panicked while holding the write
/// guard — recoverable from the controller's POV (we just take
/// the inner guard and continue). Per the no-panic rule for
/// library crates + CR round 1 on PR #598.
fn acars_config_write(
    cfg: &std::sync::RwLock<crate::acars_output::AcarsWriterConfig>,
) -> std::sync::RwLockWriteGuard<'_, crate::acars_output::AcarsWriterConfig> {
    cfg.write().unwrap_or_else(|poisoned| {
        tracing::warn!("acars writer config lock was poisoned; recovering");
        poisoned.into_inner()
    })
}

pub(in crate::controller) fn handle_set_acars_jsonl_enabled(
    state: &mut DspState,
    _dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    {
        let mut cfg = acars_config_write(&state.acars.outputs.config);
        if enabled {
            // Restore the user's last-chosen path (preserved
            // across disable/enable cycles via
            // `acars.last_user_jsonl_path`). Falls back to the
            // default if the user hasn't picked a path yet.
            // CR round 2 on PR #598.
            cfg.jsonl_path = Some(
                state
                    .acars
                    .last_user_jsonl_path
                    .clone()
                    .unwrap_or_else(|| resolve_jsonl_path("")),
            );
        } else {
            // Disable: clear `cfg.jsonl_path` so the writer
            // stops, but keep `acars.last_user_jsonl_path` so
            // re-enable restores. CR round 2 on PR #598.
            cfg.jsonl_path = None;
        }
    }
    // Wake the writer so the disable/enable takes effect even
    // if no decoded message follows. CR round 1 on PR #598.
    state.acars.outputs.notify_config_changed();
}

pub(in crate::controller) fn handle_set_acars_jsonl_path(
    state: &mut DspState,
    _dsp_tx: &mpsc::Sender<DspToUi>,
    path: &str,
) {
    let trimmed = path.trim();
    let new_value = if trimmed.is_empty() {
        // Empty apply: don't implicitly disable. If the sink
        // is currently enabled, normalize to the default path
        // (matching the user-intent "use the default"). If
        // the sink is currently disabled, just clear the
        // remembered path and stay disabled. CR round 2 on
        // PR #598.
        let currently_enabled = acars_config_write(&state.acars.outputs.config)
            .jsonl_path
            .is_some();
        if currently_enabled {
            Some(resolve_jsonl_path(""))
        } else {
            None
        }
    } else {
        Some(resolve_jsonl_path(trimmed))
    };
    state.acars.last_user_jsonl_path.clone_from(&new_value);
    // Only push to the writer's config if the sink is currently
    // enabled (Some) — otherwise we'd accidentally turn it on.
    {
        let mut cfg = acars_config_write(&state.acars.outputs.config);
        if cfg.jsonl_path.is_some() {
            cfg.jsonl_path = new_value;
        }
    }
    state.acars.outputs.notify_config_changed();
}

pub(in crate::controller) fn handle_set_acars_network_enabled(
    state: &mut DspState,
    _dsp_tx: &mpsc::Sender<DspToUi>,
    enabled: bool,
) {
    {
        let mut cfg = acars_config_write(&state.acars.outputs.config);
        if enabled {
            // Same pattern as JSONL: restore the user's last-
            // chosen address, fall back to the airframes.io
            // default. CR round 2 on PR #598.
            cfg.network_addr = Some(
                state
                    .acars
                    .last_user_network_addr
                    .clone()
                    .unwrap_or_else(|| ACARS_NETWORK_DEFAULT_ADDR.to_string()),
            );
        } else {
            cfg.network_addr = None;
        }
    }
    state.acars.outputs.notify_config_changed();
}

pub(in crate::controller) fn handle_set_acars_network_addr(
    state: &mut DspState,
    _dsp_tx: &mpsc::Sender<DspToUi>,
    addr: &str,
) {
    let trimmed = addr.trim();
    let new_value = if trimmed.is_empty() {
        // Same empty-apply semantics as JSONL: only normalize
        // to default if currently enabled; else stay
        // disabled. CR round 2 on PR #598.
        let currently_enabled = acars_config_write(&state.acars.outputs.config)
            .network_addr
            .is_some();
        if currently_enabled {
            Some(ACARS_NETWORK_DEFAULT_ADDR.to_string())
        } else {
            None
        }
    } else {
        Some(trimmed.to_string())
    };
    state.acars.last_user_network_addr.clone_from(&new_value);
    {
        let mut cfg = acars_config_write(&state.acars.outputs.config);
        if cfg.network_addr.is_some() {
            cfg.network_addr = new_value;
        }
    }
    state.acars.outputs.notify_config_changed();
}

pub(in crate::controller) fn handle_set_acars_station_id(state: &mut DspState, station_id: &str) {
    // Trim and bound at the DSP boundary so non-UI callers
    // (config replay, integration tests) can't leak
    // whitespace-only or oversized IDs into emitted JSON.
    // CR round 3 on PR #595.
    let trimmed = station_id.trim();
    acars_config_write(&state.acars.outputs.config).station_id = if trimmed.is_empty() {
        None
    } else {
        Some(
            trimmed
                .chars()
                .take(crate::acars_output::STATION_ID_MAX_CHARS)
                .collect(),
        )
    };
    state.acars.outputs.notify_config_changed();
}
