//! What the engine keeps for ACARS between blocks and commands.

use std::sync::mpsc;

use crate::acars_output::AcarsOutputs;
use crate::messages::DspToUi;

/// What the engine keeps for ACARS.
pub(in crate::controller) struct State {
    /// Live ACARS bank. May be temporarily `None` while ACARS
    /// is still engaged — specifically, the `Start` path
    /// invalidates this so `acars_decode_tap`'s lazy-init can
    /// rebuild at the live streaming rate (which differs from
    /// the engage-time rate when the device rounds). Use
    /// **`acars.pre_lock.is_some()` as the canonical "ACARS
    /// engaged" signal**; `acars.bank.is_some()` is only
    /// meaningful where the bank object itself is needed
    /// (per-block stats emission, lazy-init self-check inside
    /// the tap). Per CR rounds 4-5 on PR #584.
    pub(in crate::controller) bank: Option<sdr_acars::ChannelBank>,
    /// Snapshot of the prior source config taken at engage.
    /// Used by disengage to restore the user's tuning.
    /// (Consumer lands in T7 `handle_set_acars_enabled`.)
    pub(in crate::controller) pre_lock: Option<crate::acars_airband_lock::PreLockSnapshot>,
    /// One-shot guard: a previous `ChannelBank::new` failed.
    /// Mirrors `lrpt.init_failed` — prevents warn-spam on
    /// every subsequent IQ block. Cleared on source-stop.
    /// (Consumer lands in T6 `acars_decode_tap`.)
    pub(in crate::controller) init_failed: bool,
    /// Last `DspToUi::AcarsChannelStats` emission timestamp.
    /// Throttles stats emission to ~1 Hz per spec.
    /// (Consumer lands in T8 stats-throttle in `process_iq_block`.)
    pub(in crate::controller) stats_emitted_at: std::time::Instant,
    /// Region selecting which ACARS channel set the airband
    /// lock tunes to (issue #581). Defaults to US-6 — the
    /// only region available pre-#581. Set by the UI via
    /// `UiToDsp::SetAcarsRegion` before engage; read at
    /// engage time to pick channels + center.
    pub(in crate::controller) region: crate::acars_airband_lock::AcarsRegion,
    /// Output-writer bundle: bounded `mpsc` channel to a
    /// dedicated writer thread that owns the JSONL file +
    /// UDP socket. Shared `Arc<RwLock<AcarsWriterConfig>>`
    /// holds the runtime-mutable jsonl path / network addr /
    /// station ID; the DSP thread calls `try_send` per
    /// decoded message. Issues #578 + #596.
    pub(in crate::controller) outputs: AcarsOutputs,
    /// Most-recent user-set JSONL destination, preserved across
    /// disable/enable toggles so re-enabling restores the user's
    /// previously-chosen path rather than the default. Mirrors
    /// what would otherwise live in `AcarsWriterConfig.jsonl_path`
    /// but separated so the writer's `Some/None` "is enabled"
    /// semantics stay clean. CR round 2 on PR #598.
    pub(in crate::controller) last_user_jsonl_path: Option<std::path::PathBuf>,
    /// Same pattern as `acars.last_user_jsonl_path` for the
    /// UDP feeder. CR round 2 on PR #598.
    pub(in crate::controller) last_user_network_addr: Option<String>,
}

impl State {
    /// ACARS not engaged, with its output writer thread started.
    pub(in crate::controller) fn new(dsp_tx: mpsc::Sender<DspToUi>) -> Result<Self, String> {
        Ok(Self {
            bank: None,
            pre_lock: None,
            init_failed: false,
            stats_emitted_at: std::time::Instant::now(),
            region: crate::acars_airband_lock::AcarsRegion::default(),
            outputs: AcarsOutputs::new(dsp_tx)
                .map_err(|e| format!("ACARS output writer thread: {e}"))?,
            last_user_jsonl_path: None,
            last_user_network_addr: None,
        })
    }
}
