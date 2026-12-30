//! Airband-lock state machine for ACARS reception.
//!
//! ACARS sub-project 2 (epic #474). When `SetAcarsEnabled(true)`
//! arrives, the controller snapshots the prior source config and
//! forces airband geometry (the region's center, a source rate that
//! holds its channels, `IqFrontend` decimation = 1). Toggle off
//! restores the snapshot.
//!
//! This module is pure (no controller, no I/O, no GTK). It
//! reports what should change; the controller applies the
//! changes to its `DspState`. That split lets us TDD the
//! engage/disengage math without spinning up the full DSP
//! thread.

use crate::messages::SourceType;
use thiserror::Error;

mod rate;
pub use rate::{AIRSPY_CLEAN_NYQUIST_FRACTION, lock_rate_hz};

/// The lock's source rate for a receiver with no rate table to choose
/// from: an RTL-SDR, or an Airspy that is not open yet. [`lock_rate_hz`]
/// picks the rate for an open Airspy.
pub const ACARS_SOURCE_RATE_HZ: f64 = 2_500_000.0;

/// Locked source center frequency when ACARS is on. Midpoint
/// of the US-6 cluster (129.125–131.550 MHz).
pub const ACARS_CENTER_HZ: f64 = 130_337_500.0;

/// `IqFrontend` decimation when ACARS is on. Forces the
/// post-frontend buffer to carry the full source rate so
/// the ACARS tap reads the source's IQ unchanged.
pub const ACARS_FRONTEND_DECIM: u32 = 1;

/// Default ring-buffer cap for the recent-message `AppState`
/// ring. Spec config key `acars_recent_keep_count`.
pub const ACARS_RECENT_DEFAULT_KEEP: u32 = 500;

/// Cardinality of every named ACARS channel set. All
/// predefined regions ship with exactly this many channels so
/// the per-channel UI widgets and `[ChannelStats; N]` arrays
/// stay const-sized. Custom channel sets (issue follow-up to
/// #581) will pad / mask to this width too.
pub const ACARS_CHANNEL_COUNT: usize = 6;

/// US-6 channel set (Hz). Default for North-American operation.
pub const US_SIX_CHANNELS_HZ: [f64; ACARS_CHANNEL_COUNT] = [
    131_550_000.0,
    131_525_000.0,
    130_025_000.0,
    130_425_000.0,
    130_450_000.0,
    129_125_000.0,
];

/// Europe-6 channel set (Hz). Primary 131.725 MHz; the rest
/// are the next-most-common European ACARS frequencies. Issue
/// #581. Per the ARINC 618 / EUROCAE ED-89 spec European
/// allocations cluster between 131.4 and 131.9 MHz.
pub const EUROPE_SIX_CHANNELS_HZ: [f64; ACARS_CHANNEL_COUNT] = [
    131_725_000.0, // Primary
    131_525_000.0, // Shared with US-6
    131_550_000.0, // Shared with US-6
    131_825_000.0,
    131_450_000.0,
    131_875_000.0,
];

/// Maximum number of channels in a user-defined custom region.
/// Sized for any realistic ACARS cluster within
/// `MAX_CHANNEL_SPAN_HZ`. Issue #592.
pub const MAX_CUSTOM_CHANNELS: usize = 8;

/// Maximum allowed span (max - min) of a custom channel set
/// in Hz. Set to 2.4 MHz to leave a 100 kHz margin against
/// the 2.5 `MSps` rate an RTL-SDR is locked at (Nyquist
/// bandwidth ≈ 2.5 MHz).
/// Issue #592.
pub const MAX_CHANNEL_SPAN_HZ: f64 = 2_400_000.0;

/// Error variants returned by [`validate_custom_channels`].
/// `Display` derive produces user-facing toast text via
/// `thiserror::Error`. Issue #592 / CR round 2 on PR #598.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum CustomChannelError {
    #[error("Custom channel list is empty")]
    Empty,
    #[error("Too many custom channels ({count}); maximum is {max}")]
    TooMany { count: usize, max: usize },
    #[error("Invalid custom-channel frequency: {value}")]
    InvalidFrequency { value: f64 },
    #[error(
        "Span {:.3} MHz exceeds {:.3} MHz limit ({:.3} to {:.3} MHz)",
        *span_hz / 1_000_000.0,
        MAX_CHANNEL_SPAN_HZ / 1_000_000.0,
        *low_hz / 1_000_000.0,
        *high_hz / 1_000_000.0
    )]
    SpanExceeded {
        low_hz: f64,
        high_hz: f64,
        span_hz: f64,
    },
}

/// Validate a slice of custom-channel frequencies (Hz). Returns
/// `Ok(())` if the list is non-empty, ≤ `MAX_CUSTOM_CHANNELS`,
/// all values are finite + positive, and `max - min ≤
/// MAX_CHANNEL_SPAN_HZ`. Issue #592.
pub fn validate_custom_channels(chans: &[f64]) -> Result<(), CustomChannelError> {
    if chans.is_empty() {
        return Err(CustomChannelError::Empty);
    }
    if chans.len() > MAX_CUSTOM_CHANNELS {
        return Err(CustomChannelError::TooMany {
            count: chans.len(),
            max: MAX_CUSTOM_CHANNELS,
        });
    }
    for &c in chans {
        if !c.is_finite() || c <= 0.0 {
            return Err(CustomChannelError::InvalidFrequency { value: c });
        }
    }
    let (mut min, mut max) = (chans[0], chans[0]);
    for &c in &chans[1..] {
        if c < min {
            min = c;
        }
        if c > max {
            max = c;
        }
    }
    let span = max - min;
    if span > MAX_CHANNEL_SPAN_HZ {
        return Err(CustomChannelError::SpanExceeded {
            low_hz: min,
            high_hz: max,
            span_hz: span,
        });
    }
    Ok(())
}

/// Predefined ACARS channel set. Issue #581. The DSP layer
/// (`sdr_acars::ChannelBank`) is region-agnostic — all this
/// type does is pick which fixed array to feed it and where
/// to center the source. Custom (user-defined) channel sets
/// are a deferred follow-up (#592).
///
/// `#[non_exhaustive]` so a future region addition (e.g. AU,
/// or the deferred `Custom` variant) is a non-breaking change
/// for downstream crates: external consumers can no longer
/// rely on exhaustive matching, which is exactly the contract
/// this enum needs given its forward-compat plan. CR round 1
/// on PR #593.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum AcarsRegion {
    /// North America (default). Six channels in 129.125–
    /// 131.550 MHz.
    #[default]
    Us6,
    /// Europe. Six channels clustered in 131.450–131.875 MHz.
    Europe,
    /// User-defined channel set. Frequencies in Hz; validated
    /// via `validate_custom_channels` at construction time.
    /// Issue #592.
    Custom(Box<[f64]>),
}

impl AcarsRegion {
    /// Channels for this region (Hz). Returns a borrowed slice
    /// so all variants — including `Custom` — share one
    /// accessor. Issue #592.
    #[must_use]
    pub fn channels(&self) -> &[f64] {
        match self {
            Self::Us6 => &US_SIX_CHANNELS_HZ,
            Self::Europe => &EUROPE_SIX_CHANNELS_HZ,
            Self::Custom(c) => c,
        }
    }

    /// Source center frequency for this region (Hz). Computed
    /// as the midpoint of `min(channels)` and `max(channels)`
    /// so the cluster sits symmetrically inside the source's
    /// Nyquist window.
    #[must_use]
    pub fn center_hz(&self) -> f64 {
        let chans = self.channels();
        if chans.is_empty() {
            // `Custom([])` placeholder shouldn't reach engage,
            // but keep this defensive — return 0.0.
            return 0.0;
        }
        let mut min = chans[0];
        let mut max = chans[0];
        for &c in &chans[1..] {
            if c < min {
                min = c;
            }
            if c > max {
                max = c;
            }
        }
        f64::midpoint(min, max)
    }

    /// Stable string id used as the `acars_region` config key
    /// value. Round-trips with `from_config_id`. The `Custom`
    /// arm always returns `"custom"`; the actual channel list
    /// is persisted under a separate `acars_custom_channels`
    /// config key.
    #[must_use]
    pub fn config_id(&self) -> &'static str {
        match self {
            Self::Us6 => "us-6",
            Self::Europe => "europe",
            Self::Custom(_) => "custom",
        }
    }

    /// Inverse of `config_id`. Falls back to default on
    /// unrecognised strings. Returns `Custom(Box::new([]))`
    /// for `"custom"` — the load-side caller in
    /// `window.rs::startup_replay` populates the actual
    /// frequencies from `acars_custom_channels`.
    #[must_use]
    pub fn from_config_id(id: &str) -> Self {
        match id {
            "europe" => Self::Europe,
            "custom" => Self::Custom(Box::new([])),
            _ => Self::Us6,
        }
    }

    /// Display label for the Aviation panel combo row.
    #[must_use]
    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Us6 => "United States (US-6)",
            Self::Europe => "Europe",
            Self::Custom(_) => "Custom",
        }
    }
}

/// Minimum interval between `DspToUi::AcarsChannelStats`
/// emissions. Spec calls out ~1 Hz cadence.
pub const ACARS_STATS_EMIT_INTERVAL_MS: u64 = 1_000;

/// Pre-lock config snapshot. Captured on `SetAcarsEnabled(true)`,
/// applied on `SetAcarsEnabled(false)` to restore the user's prior
/// tuning.
#[derive(Clone, Debug, PartialEq)]
pub struct PreLockSnapshot {
    /// Source sample rate before the lock engaged (Hz).
    pub source_rate_hz: f64,
    /// Source center frequency before the lock engaged (Hz).
    pub center_freq_hz: f64,
    /// VFO offset (relative to center) before the lock (Hz).
    pub vfo_offset_hz: f64,
    /// Source type at the moment of engage. Used by
    /// source-type-change auto-disable to verify the user
    /// is restoring to the same kind of source.
    pub source_type: SourceType,
    /// Frontend decimation ratio for `source_rate_hz`: the one found at
    /// engage, or the automatic one once a Play has opened the receiver
    /// under the lock (#1219). The controller puts it back on disengage
    /// if the receiver gives that rate again, which keeps a manual
    /// choice. At another rate it uses the automatic ratio (#1075).
    pub frontend_decim: u32,
}

/// Failure modes for `SetAcarsEnabled(true)`. Sent back to
/// the UI inside `DspToUi::AcarsEnabledChanged(Err(...))`.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum AcarsEnableError {
    /// Active source isn't a local USB SDR — ACARS drives the
    /// tuner directly, so network/file/`rtl_tcp` sources are
    /// rejected by `engage` (never retune a remote dongle the
    /// user isn't physically driving). Spec section
    /// "Source-type gate"; Airspy added per issue #849.
    #[error("ACARS reception requires a local USB SDR source — RTL-SDR or Airspy (current: {0:?})")]
    UnsupportedSourceType(SourceType),

    /// `ChannelBank::new` rejected the channel list. Wraps
    /// the lower-layer error message so the UI can surface
    /// it to the user.
    #[error("ChannelBank construction failed: {0}")]
    ChannelBankInit(String),

    /// Source backend rejected `set_sample_rate` or `tune` for the
    /// lock or its release. The text names which of the two failed.
    #[error("{0}")]
    SourceRetuneFailed(String),

    /// The receiver is no longer connected, and the DSP has sent the one
    /// message that says so ([`Self::already_told`]).
    #[error("connection to the receiver lost")]
    ReceiverLost,

    /// Frontend rejected the forced decimation factor.
    #[error("frontend rejected decim={ACARS_FRONTEND_DECIM}: {0}")]
    FrontendDecimFailed(String),

    /// `rebuild_frontend` failed after rate/center change. The
    /// `IqFrontend`'s filter taps + DC blocker are sized off the
    /// active sample rate, so a rate change without a rebuild
    /// leaves the DSP graph configured for the wrong geometry.
    #[error("frontend rebuild failed: {0}")]
    FrontendRebuildFailed(String),

    /// `rebuild_vfo` failed after frontend rebuild. The `RxVfo`
    /// resamples from frontend-effective rate to demod IF rate,
    /// so a rate change requires a fresh VFO with the new
    /// resample ratio.
    #[error("VFO rebuild failed: {0}")]
    VfoRebuildFailed(String),

    /// An IQ recording is in progress. Engaging ACARS forces the
    /// source to the airband rate and disengaging restores the
    /// pre-lock rate; either would silently desync the recording's
    /// header sample rate from its data (#695).
    #[error("stop the IQ recording before toggling ACARS (it changes the sample rate)")]
    IqRecordingActive,

    /// Scanner is currently running. The scanner mutates source
    /// rate / center / decimation directly via
    /// `apply_scanner_commands`, bypassing the `UiToDsp` dispatcher
    /// (and therefore the airband-lock guards on those commands).
    /// Engage refuses while the scanner is enabled — the user
    /// must disable the scanner first. CR round 16 on PR #584.
    #[error("ACARS cannot engage while the scanner is running")]
    ScannerActive,

    /// The auto-recorder has an outstanding WEFAX tune to restore.
    #[error("ACARS cannot engage until the satellite pass returns the receiver")]
    SatelliteActive,

    /// Orbcomm decoding holds the frontend at decimation 1. ACARS
    /// forces the same decimation and would save Orbcomm's forced value
    /// as the user's setting, so whichever lock was released first would
    /// pull the decimation out from under the other (#1063).
    #[error("ACARS cannot engage while Orbcomm decoding is on")]
    OrbcommActive,
}

impl AcarsEnableError {
    /// GTK acts on the reply and shows no text for it.
    #[must_use]
    pub fn already_told(&self) -> bool {
        matches!(self, Self::ReceiverLost)
    }

    /// What the user reads. The error's own words do not say that ACARS
    /// needed the change.
    #[must_use]
    pub fn message(&self) -> String {
        format!("ACARS: {self}")
    }
}

/// Current source-side configuration the airband-lock state
/// machine reads to compute what to change. The controller
/// fills this from `DspState` at the moment of toggle.
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentSourceState {
    pub source_rate_hz: f64,
    pub center_freq_hz: f64,
    pub vfo_offset_hz: f64,
    pub source_type: SourceType,
    pub frontend_decim: u32,
    /// The rates the open receiver offers; empty while it is closed.
    pub sample_rates_hz: Vec<f64>,
}

/// What `engage` decides should happen. The controller
/// applies these and stores the snapshot in `DspState`.
#[derive(Clone, Debug, PartialEq)]
pub struct EngagePlan {
    pub target_source_rate_hz: f64,
    pub target_center_hz: f64,
    pub target_frontend_decim: u32,
    pub snapshot: PreLockSnapshot,
}

/// What `disengage` decides should happen.
#[derive(Clone, Debug, PartialEq)]
pub struct DisengagePlan {
    pub target_source_rate_hz: f64,
    pub target_center_hz: f64,
    pub target_vfo_offset_hz: f64,
}

/// True for source types the ACARS airband lock can drive: local
/// USB SDRs whose rate/tune the lock may retune at will. Remote
/// (`rtl_tcp`), network, and file sources stay rejected — the lock
/// must not retune a dongle the user isn't physically driving, and
/// file playback has no tuner at all. Single source of truth for
/// the engage gate AND the controller's switch-while-engaged
/// auto-disable. Per issue #849.
#[must_use]
pub fn source_supports_acars(source_type: SourceType) -> bool {
    matches!(source_type, SourceType::RtlSdr | SourceType::Airspy)
}

/// Compute the changes that engage the airband lock. Pure —
/// the controller calls this BEFORE touching any source state.
///
/// # Errors
///
/// Returns [`AcarsEnableError::UnsupportedSourceType`] unless
/// [`source_supports_acars`] — local USB sources only (RTL-SDR or
/// Airspy). [`lock_rate_hz`] picks the rate the plan asks for.
///
/// `region` selects which channel set the resulting plan tunes
/// to (issue #581). The default is `AcarsRegion::Us6` —
/// callers that don't care can pass `Default::default()` and
/// preserve the pre-#581 behaviour.
pub fn engage(
    current: &CurrentSourceState,
    region: &AcarsRegion,
) -> Result<EngagePlan, AcarsEnableError> {
    if !source_supports_acars(current.source_type) {
        return Err(AcarsEnableError::UnsupportedSourceType(current.source_type));
    }
    // Reject empty / invalid Custom regions before computing
    // geometry. `from_config_id("custom")` builds a placeholder
    // `Custom(Box::new([]))` that should never reach engage —
    // window.rs::startup_replay validates and falls back to the
    // default region on stale config, but defending here keeps
    // an `target_center_hz = 0.0` from leaking through if any
    // future path constructs an empty Custom and dispatches it.
    // CR round 1 on PR #598.
    if let AcarsRegion::Custom(chans) = region {
        validate_custom_channels(chans).map_err(|e| {
            AcarsEnableError::ChannelBankInit(format!("invalid custom-channel set: {e}"))
        })?;
    }
    Ok(EngagePlan {
        target_source_rate_hz: lock_rate_hz(current.source_type, &current.sample_rates_hz, region),
        target_center_hz: region.center_hz(),
        target_frontend_decim: ACARS_FRONTEND_DECIM,
        snapshot: PreLockSnapshot {
            source_rate_hz: current.source_rate_hz,
            center_freq_hz: current.center_freq_hz,
            vfo_offset_hz: current.vfo_offset_hz,
            source_type: current.source_type,
            frontend_decim: current.frontend_decim,
        },
    })
}

/// Compute the changes that release the airband lock and
/// restore the user's prior config. Pure.
///
/// The decimation is not in the plan: which ratio goes back depends on
/// the rate the receiver gives, which only the controller sees.
#[must_use]
pub fn disengage(snapshot: &PreLockSnapshot) -> DisengagePlan {
    DisengagePlan {
        target_source_rate_hz: snapshot.source_rate_hz,
        target_center_hz: snapshot.center_freq_hz,
        target_vfo_offset_hz: snapshot.vfo_offset_hz,
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn rtl_state() -> CurrentSourceState {
        CurrentSourceState {
            source_rate_hz: 1_024_000.0,
            center_freq_hz: 162_550_000.0,
            vfo_offset_hz: -25_000.0,
            source_type: SourceType::RtlSdr,
            frontend_decim: 4,
            sample_rates_hz: Vec::new(),
        }
    }

    #[test]
    fn engage_snapshots_and_emits_target_geometry() {
        let plan =
            engage(&rtl_state(), &AcarsRegion::default()).expect("RTL-SDR engage should succeed");
        assert_eq!(plan.target_source_rate_hz, ACARS_SOURCE_RATE_HZ);
        assert_eq!(plan.target_center_hz, ACARS_CENTER_HZ);
        assert_eq!(plan.target_frontend_decim, ACARS_FRONTEND_DECIM);
        assert_eq!(plan.snapshot.source_rate_hz, 1_024_000.0);
        assert_eq!(plan.snapshot.center_freq_hz, 162_550_000.0);
        assert_eq!(plan.snapshot.vfo_offset_hz, -25_000.0);
        assert_eq!(plan.snapshot.source_type, SourceType::RtlSdr);
        assert_eq!(plan.snapshot.frontend_decim, 4);
    }

    #[test]
    fn engage_rejects_empty_custom_region() {
        // CR round 1 on PR #598: an empty `Custom` region (the
        // placeholder `from_config_id("custom")` returns when
        // saved channels haven't been validated yet) must not
        // reach engage. Without this guard, `center_hz()`
        // returns 0.0 and the controller would retune to 0 Hz.
        let region = AcarsRegion::Custom(Box::new([]));
        match engage(&rtl_state(), &region) {
            Err(AcarsEnableError::ChannelBankInit(msg)) => {
                assert!(
                    msg.contains("invalid custom-channel set"),
                    "error wraps validate_custom_channels output: {msg}"
                );
            }
            other => panic!("expected ChannelBankInit, got {other:?}"),
        }
    }

    #[test]
    fn engage_rejects_oversized_custom_region() {
        #[allow(clippy::cast_precision_loss)]
        let chans: Vec<f64> = (0..=MAX_CUSTOM_CHANNELS)
            .map(|i| 131_000_000.0 + (i as f64) * 100_000.0)
            .collect();
        let region = AcarsRegion::Custom(chans.into_boxed_slice());
        match engage(&rtl_state(), &region) {
            Err(AcarsEnableError::ChannelBankInit(msg)) => {
                assert!(msg.contains("Too many custom channels"), "msg={msg}");
            }
            other => panic!("expected ChannelBankInit, got {other:?}"),
        }
    }

    #[test]
    fn engage_accepts_valid_custom_region() {
        let region = AcarsRegion::Custom(Box::new([131_550_000.0, 131_525_000.0]));
        let plan = engage(&rtl_state(), &region).expect("valid Custom region engages");
        assert_eq!(plan.target_center_hz, region.center_hz());
    }

    #[test]
    fn engage_accepts_airspy() {
        // #849: Airspy engages with the same plan shape as RTL,
        // snapshotting the user's state for the disengage restore.
        // #1066: the rate comes from the receiver's own table.
        let mut state = rtl_state();
        state.source_type = SourceType::Airspy;
        state.source_rate_hz = 2_500_000.0;
        state.sample_rates_hz = vec![10_000_000.0, 2_500_000.0];
        let plan = engage(&state, &AcarsRegion::default()).expect("airspy engages");
        assert_eq!(plan.target_source_rate_hz, 10_000_000.0);
        assert_eq!(plan.target_frontend_decim, ACARS_FRONTEND_DECIM);
        assert_eq!(plan.snapshot.source_type, SourceType::Airspy);
        assert_eq!(plan.snapshot.source_rate_hz, 2_500_000.0);
    }

    #[test]
    fn acars_capability_is_local_usb_only() {
        assert!(source_supports_acars(SourceType::RtlSdr));
        assert!(source_supports_acars(SourceType::Airspy));
        assert!(!source_supports_acars(SourceType::Network));
        assert!(!source_supports_acars(SourceType::File));
        assert!(!source_supports_acars(SourceType::RtlTcp));
    }

    #[test]
    fn engage_rejects_non_rtl_sources() {
        for bad in [SourceType::Network, SourceType::File, SourceType::RtlTcp] {
            let mut state = rtl_state();
            state.source_type = bad;
            match engage(&state, &AcarsRegion::default()) {
                Err(AcarsEnableError::UnsupportedSourceType(t)) => assert_eq!(t, bad),
                other => panic!("source={bad:?} expected UnsupportedSourceType, got {other:?}"),
            }
        }
    }

    #[test]
    fn engage_with_europe_region_targets_europe_center() {
        let plan = engage(&rtl_state(), &AcarsRegion::Europe)
            .expect("RTL-SDR + Europe engage should succeed");
        assert_eq!(plan.target_center_hz, AcarsRegion::Europe.center_hz());
        // Sanity: Europe's center is well above US-6's. Pin a
        // ballpark range so a future channel-list edit that
        // accidentally collapses the cluster still trips here.
        assert!(plan.target_center_hz > 131_000_000.0);
        assert!(plan.target_center_hz < 132_000_000.0);
    }

    #[test]
    fn region_config_id_round_trips() {
        for region in [AcarsRegion::Us6, AcarsRegion::Europe] {
            let id = region.config_id();
            assert_eq!(AcarsRegion::from_config_id(id), region);
        }
        // Unknown id falls back to default.
        assert_eq!(
            AcarsRegion::from_config_id("does-not-exist"),
            AcarsRegion::Us6
        );
    }

    #[test]
    fn disengage_returns_snapshotted_geometry_verbatim() {
        let plan = engage(&rtl_state(), &AcarsRegion::default()).unwrap();
        let restore = disengage(&plan.snapshot);
        assert_eq!(restore.target_source_rate_hz, 1_024_000.0);
        assert_eq!(restore.target_center_hz, 162_550_000.0);
        assert_eq!(restore.target_vfo_offset_hz, -25_000.0);
    }

    #[test]
    fn engage_then_disengage_is_a_round_trip() {
        let original = rtl_state();
        let plan = engage(&original, &AcarsRegion::default()).unwrap();
        let restore = disengage(&plan.snapshot);
        assert_eq!(restore.target_source_rate_hz, original.source_rate_hz);
        assert_eq!(restore.target_center_hz, original.center_freq_hz);
        assert_eq!(restore.target_vfo_offset_hz, original.vfo_offset_hz);
    }

    #[test]
    fn validate_rejects_empty() {
        assert_eq!(
            validate_custom_channels(&[]),
            Err(CustomChannelError::Empty)
        );
    }

    #[test]
    fn validate_accepts_single_channel() {
        assert_eq!(validate_custom_channels(&[131_550_000.0]), Ok(()));
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn validate_accepts_max_count() {
        let chans: Vec<f64> = (0..MAX_CUSTOM_CHANNELS)
            .map(|i| 131_000_000.0 + (i as f64) * 100_000.0)
            .collect();
        assert_eq!(validate_custom_channels(&chans), Ok(()));
    }

    #[test]
    #[allow(clippy::cast_precision_loss)]
    fn validate_rejects_too_many() {
        let chans: Vec<f64> = (0..=MAX_CUSTOM_CHANNELS)
            .map(|i| 131_000_000.0 + (i as f64) * 100_000.0)
            .collect();
        assert_eq!(
            validate_custom_channels(&chans),
            Err(CustomChannelError::TooMany {
                count: MAX_CUSTOM_CHANNELS + 1,
                max: MAX_CUSTOM_CHANNELS,
            })
        );
    }

    #[test]
    fn validate_rejects_nan() {
        match validate_custom_channels(&[131_550_000.0, f64::NAN]) {
            Err(CustomChannelError::InvalidFrequency { .. }) => {}
            other => panic!("expected InvalidFrequency, got {other:?}"),
        }
    }

    #[test]
    fn validate_rejects_inf() {
        match validate_custom_channels(&[131_550_000.0, f64::INFINITY]) {
            Err(CustomChannelError::InvalidFrequency { .. }) => {}
            other => panic!("expected InvalidFrequency, got {other:?}"),
        }
    }

    #[test]
    fn validate_rejects_negative_or_zero() {
        match validate_custom_channels(&[131_550_000.0, 0.0]) {
            Err(CustomChannelError::InvalidFrequency { value: 0.0 }) => {}
            other => panic!("expected InvalidFrequency(0.0), got {other:?}"),
        }
        match validate_custom_channels(&[131_550_000.0, -1.0]) {
            Err(CustomChannelError::InvalidFrequency { value: -1.0 }) => {}
            other => panic!("expected InvalidFrequency(-1.0), got {other:?}"),
        }
    }

    #[test]
    fn validate_accepts_span_just_under() {
        // 2.4 MHz exact span — accepted (the constraint is ≤).
        assert_eq!(
            validate_custom_channels(&[129_125_000.0, 131_525_000.0]),
            Ok(())
        );
    }

    #[test]
    fn validate_rejects_span_just_over() {
        // 2.5 MHz — rejected.
        match validate_custom_channels(&[129_000_000.0, 131_500_000.0]) {
            Err(CustomChannelError::SpanExceeded {
                low_hz,
                high_hz,
                span_hz,
            }) => {
                assert!((low_hz - 129_000_000.0).abs() < 1.0);
                assert!((high_hz - 131_500_000.0).abs() < 1.0);
                assert!((span_hz - 2_500_000.0).abs() < 1.0);
            }
            other => panic!("expected SpanExceeded, got {other:?}"),
        }
    }

    #[test]
    fn custom_channel_error_display_span_exceeded() {
        let err = CustomChannelError::SpanExceeded {
            low_hz: 129_000_000.0,
            high_hz: 131_500_000.0,
            span_hz: 2_500_000.0,
        };
        let s = format!("{err}");
        assert!(s.contains("2.5"), "span value present: {s}");
        assert!(s.contains("129"), "low freq present: {s}");
        assert!(s.contains("131"), "high freq present: {s}");
    }

    #[test]
    fn from_config_id_round_trips_custom() {
        // Custom is a placeholder — channels live in a separate
        // config key, loaded by window.rs::startup-replay.
        let r = AcarsRegion::from_config_id("custom");
        assert_eq!(r.config_id(), "custom");
        // Empty placeholder: from_config_id returns Custom([])
        // unconditionally; the actual frequencies are populated
        // by the load-side caller.
        assert_eq!(r.channels(), &[] as &[f64]);
    }

    #[test]
    fn channels_accessor_returns_borrowed_slice() {
        let us = AcarsRegion::Us6;
        let eu = AcarsRegion::Europe;
        assert_eq!(us.channels().len(), ACARS_CHANNEL_COUNT);
        assert_eq!(eu.channels().len(), ACARS_CHANNEL_COUNT);

        let custom = AcarsRegion::Custom(Box::from([131_550_000.0, 131_525_000.0].as_slice()));
        assert_eq!(custom.channels().len(), 2);
        assert!((custom.channels()[0] - 131_550_000.0).abs() < 1.0);
    }

    #[test]
    fn display_label_custom() {
        let custom = AcarsRegion::Custom(Box::from([131_550_000.0].as_slice()));
        assert_eq!(custom.display_label(), "Custom");
    }
}
