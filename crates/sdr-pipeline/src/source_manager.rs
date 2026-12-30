//! Source manager — registration and lifecycle for IQ sources.
//!
//! Ports SDR++ `SourceManager`. Manages the set of available IQ sources
//! (RTL-SDR, Network, File) and controls which one is active.

use sdr_types::{Complex, SourceError};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::time::Duration;

/// The result of one IQ read. A nonempty read never spans a stream
/// boundary. Keep any future gap metadata alongside the sample count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOutcome {
    #[non_exhaustive]
    Samples { count: NonZeroUsize },
    /// No complete pair arrived within the caller's budget.
    Idle,
    /// Natural end of finite input. A failed producer returns an error.
    EndOfStream,
}

impl ReadOutcome {
    /// Classify a live read, where zero means the producer is still active.
    #[must_use]
    pub fn from_count(count: usize) -> Self {
        NonZeroUsize::new(count).map_or(Self::Idle, |count| Self::Samples { count })
    }

    #[must_use]
    pub fn sample_count(self) -> usize {
        match self {
            Self::Samples { count, .. } => count.get(),
            Self::Idle | Self::EndOfStream => 0,
        }
    }
}

/// Cumulative lost IQ pairs since the receiver opened.
/// Driver loss includes overruns reported at shutdown without a following
/// transfer. Bridge loss counts delivered pairs the app could not enqueue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IqLoss {
    pub driver: u64,
    pub bridge: u64,
}

impl IqLoss {
    #[must_use]
    pub fn since(self, baseline: Self) -> Self {
        Self {
            driver: self.driver.saturating_sub(baseline.driver),
            bridge: self.bridge.saturating_sub(baseline.bridge),
        }
    }

    /// Both counts together, as for two receivers of one session.
    #[must_use]
    pub fn plus(self, more: Self) -> Self {
        Self {
            driver: self.driver.saturating_add(more.driver),
            bridge: self.bridge.saturating_add(more.bridge),
        }
    }
}

/// Cumulative loss at three positions along a buffered IQ stream.
/// Each nonempty read returns samples from one side of a gap only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IqLossSnapshot {
    /// Loss observed at delivery time, including a final application overrun.
    pub live: IqLoss,
    /// Additional driver loss known only after join, with no sample position.
    pub unplaced_driver: u64,
    /// Loss preceding the most recently enqueued block.
    pub queued: IqLoss,
    /// Loss preceding the samples in the last nonempty read. When a change
    /// by the reader restarts a running stream, as an Airspy tune does, the
    /// source drops what it had queued and this moves to the loss counted
    /// so far. From there it changes only for loss inside the samples the
    /// reader receives.
    pub read: IqLoss,
}

impl IqLossSnapshot {
    /// Session status includes late reports. WAV boundaries use only live
    /// counters because a late report can predate the start of a recording.
    #[must_use]
    pub fn total(self) -> IqLoss {
        IqLoss {
            driver: self.live.driver.saturating_add(self.unplaced_driver),
            bridge: self.live.bridge,
        }
    }
}

/// Trait for an IQ signal source.
///
/// Implemented by each source module (RTL-SDR, network, file).
pub trait Source: Send {
    /// Human-readable name (e.g., "RTL-SDR", "Network").
    fn name(&self) -> &str;

    /// Start producing IQ samples.
    fn start(&mut self) -> Result<(), SourceError>;

    /// Stop producing samples.
    fn stop(&mut self) -> Result<(), SourceError>;

    /// Tune to a frequency in Hz.
    fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError>;

    /// Tune a running source immediately. Sources that cache or defer
    /// requests must reject a handoff they cannot apply to the live stream.
    fn tune_now(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        self.tune(frequency_hz)
    }

    /// Apply a live tune and start a fresh segment, even at the same
    /// frequency. No queued or in-flight pre-tune samples may be returned.
    /// The caller still has to allow the radio and DSP filters to settle.
    /// A source without this guarantee must reject before tuning.
    fn tune_fresh(&mut self, _frequency_hz: f64) -> Result<(), SourceError> {
        Err(SourceError::TuneFailed(
            "Source cannot establish a fresh IQ stream".into(),
        ))
    }

    /// Opaque continuity marker for sources that cannot count lost pairs.
    /// Compare only within one open session. The marker changes after a
    /// fresh tune and on the first nonempty read after a possible gap.
    /// A read never straddles a boundary. Empty reads keep the last marker.
    fn read_segment(&self) -> Option<u64> {
        None
    }

    /// Conservative physical tuner bands, ordered low to high, before
    /// converter correction. Empty means the source cannot verify coverage.
    fn tuner_bands(&self) -> &[std::ops::RangeInclusive<u32>] {
        &[]
    }

    /// List of supported sample rates in Hz.
    fn sample_rates(&self) -> &[f64];

    /// Current sample rate in Hz.
    fn sample_rate(&self) -> f64;

    /// Set sample rate.
    fn set_sample_rate(&mut self, rate: f64) -> Result<(), SourceError>;

    /// Live sources wait at most `max_wait` for the first complete IQ
    /// pair and return available pairs without waiting to fill `output`.
    /// Zero requests a nonblocking live read. Reader failure is an error.
    ///
    /// Finite playback reads synchronously and reports EOF on a separate
    /// read. The live wait budget does not bound filesystem I/O. An empty
    /// output returns `Idle` immediately without consuming samples.
    fn read_samples(
        &mut self,
        output: &mut [Complex],
        max_wait: Duration,
    ) -> Result<ReadOutcome, SourceError>;

    /// Optional session counters, retained through stop until the next start.
    fn iq_loss(&self) -> Option<IqLossSnapshot> {
        None
    }

    /// Set tuner gain in tenths of dB (no-op default for non-tuner sources).
    fn set_gain(&mut self, _gain_tenths: i32) -> Result<(), SourceError> {
        Ok(())
    }

    /// Set AGC mode (no-op default for non-tuner sources).
    fn set_gain_mode(&mut self, _manual: bool) -> Result<(), SourceError> {
        Ok(())
    }

    /// Set the gain mode and the gain as one edit.
    ///
    /// There is no default, so that each source says what one edit is for
    /// it. Two separate calls are wrong for a source that restores its last
    /// confirmed profile when a write is refused: a failure between the two
    /// leaves the mode of one profile with the gain of another. A source
    /// whose hardware takes two writes makes both calls. A source without
    /// a tuner does nothing.
    fn set_gain_profile(&mut self, manual: bool, gain_tenths: i32) -> Result<(), SourceError>;

    /// Get available gain values in tenths of dB (empty for non-tuner sources).
    fn gains(&self) -> &[i32] {
        &[]
    }

    /// Set PPM frequency correction (no-op default for non-tuner sources).
    fn set_ppm_correction(&mut self, _ppm: i32) -> Result<(), SourceError> {
        Ok(())
    }

    /// Set the upconverter offset in Hz (no-op default for sources
    /// without a hardware tuner). When non-zero, the source tunes the
    /// hardware to `display_frequency + offset` while every other
    /// layer — state, spectrum labels, bookmarks, scanner — keeps
    /// working in display frequencies. Models a SpyVerter-style
    /// upconverter (HF shifted up by 120 MHz, so hearing 10 MHz means
    /// tuning the tuner to 130 MHz) or a Ham-It-Up (+125 MHz).
    /// Per issue #848 phase 4.
    fn set_converter_offset(&mut self, _offset_hz: f64) -> Result<(), SourceError> {
        Ok(())
    }

    /// UI-facing connection state for `rtl_tcp` clients. Only the
    /// network `RtlTcpSource` implements this meaningfully — every
    /// other source returns `None`. Lets the UI poll the active
    /// source without downcasting to the concrete type.
    ///
    /// Returns a projected form (`Instant`-free) so the type can
    /// live in `sdr-types` without pulling in scheduling primitives
    /// that don't cross crate boundaries cleanly.
    fn rtl_tcp_connection_state(&self) -> Option<sdr_types::RtlTcpConnectionState> {
        None
    }

    // ----------------------------------------------------------
    //  Device-specific command hooks
    // ----------------------------------------------------------

    /// Unique USB serial verified against the open RTL-SDR, for matching a saved bias-T
    /// request to the actual dongle. Unknown receivers get no automatic ON.
    fn rtl_serial(&self) -> Option<&str> {
        None
    }

    /// Enable or disable the receiver's bias tee (powers an inline LNA).
    /// A request that the receiver did not acknowledge returns
    /// [`SourceError::AntennaPower`], which says whether power is known to
    /// be off afterwards. A receiver that is no longer connected returns
    /// [`SourceError::Disconnected`].
    fn set_bias_tee(&mut self, _enabled: bool) -> Result<(), SourceError> {
        Ok(())
    }

    /// Set the RTL2832 direct-sampling mode (0 = off, 1 = I
    /// branch, 2 = Q branch). Only the `rtl_tcp` client and a
    /// direct RTL-SDR USB source honor this; other sources
    /// accept silently.
    fn set_direct_sampling(&mut self, _mode: i32) -> Result<(), SourceError> {
        Ok(())
    }

    /// Enable or disable the tuner's offset-tuning mode (shifts
    /// the LO away from the tuned frequency to dodge DC spur).
    fn set_offset_tuning(&mut self, _enabled: bool) -> Result<(), SourceError> {
        Ok(())
    }

    /// Enable or disable RTL2832 digital AGC. Distinct from the
    /// analog tuner AGC already handled by `set_gain_mode` — an
    /// RTL-SDR dongle exposes both independent loops.
    fn set_rtl_agc(&mut self, _enabled: bool) -> Result<(), SourceError> {
        Ok(())
    }

    /// Set tuner gain by index into the `gains()` table. Useful
    /// for the `rtl_tcp` client where the server advertises the
    /// gain count but the caller may not know the individual dB
    /// values (see `dongle_info_t` — count without table).
    fn set_gain_by_index(&mut self, _index: u32) -> Result<(), SourceError> {
        Ok(())
    }

    /// Toggle loop-on-EOF for the file playback source. `true`
    /// rewinds to the start of the file at EOF and keeps
    /// streaming; `false` stops the source at EOF. Only the
    /// `FileSource` honors this; other sources accept silently.
    /// Per issue #236.
    fn set_looping(&mut self, _looping: bool) -> Result<(), SourceError> {
        Ok(())
    }

    // ----------------------------------------------------------
    //  RTL-TCP sticky-command replay snapshot (#396 round 3)
    //
    //  `RtlTcpSource` accumulates the latest value for each wire
    //  command (gain, AGC, PPM, bias tee, direct sampling, etc.)
    //  in its `SharedState` so reconnects replay those settings
    //  onto the fresh stream and the server's view matches the
    //  UI's. A controller-driven source REBUILD (manual retry
    //  after an auth or takeover flow) destroys the old source
    //  and constructs a new one — without these two hooks, the
    //  new source starts with a blank replay cache and the user
    //  loses gain / AGC / PPM / etc. until they touch each
    //  control. These methods let the controller shuttle the
    //  cache across the rebuild boundary without downcasting to
    //  the concrete RtlTcpSource type. Default no-op so other
    //  source impls ignore them entirely.
    // ----------------------------------------------------------

    /// Snapshot the RTL-TCP sticky-command replay cache. `None`
    /// for every source except `RtlTcpSource`.
    fn rtl_tcp_sticky_snapshot(&self) -> Option<RtlTcpStickySnapshot> {
        None
    }

    /// Restore a previously-captured sticky-command replay cache
    /// before `start()`. No-op for every source except
    /// `RtlTcpSource`; the RTL-TCP impl seeds its internal
    /// atomics so the next reconnect replays the saved values.
    fn rtl_tcp_restore_sticky_snapshot(&mut self, _snapshot: &RtlTcpStickySnapshot) {}
}

/// Number of tuner IF gain stages addressable by the `rtl_tcp`
/// `SetIfGain` command (upper 16 bits of the param select the stage,
/// 1-based; E4000 exposes six). Sticky replay keeps one value per stage.
pub const RTL_TCP_IF_GAIN_STAGES: usize = 6;

/// Snapshot of `RtlTcpSource`'s sticky-command replay cache,
/// plain `u32` fields so it can live in `sdr-pipeline` without
/// forcing a dep on `sdr-source-network`. The atomics inside
/// `SharedState` use `u32` bit representations throughout, so
/// passing raw values through is semantically identical to
/// copying the atomics themselves. Order + set must mirror
/// `SharedState`'s sticky fields — dropping one here silently
/// drops it across a rebuild.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtlTcpStickySnapshot {
    /// `replay_mask` bit-per-op sentinel — bit `i` set means op
    /// `0x01 + i` has had at least one value recorded, and the
    /// reconnect path should resend it.
    pub replay_mask: u32,
    pub last_center_freq_hz: u32,
    pub last_sample_rate_hz: u32,
    pub last_gain_mode: u32,
    pub last_tuner_gain: u32,
    pub last_ppm: u32,
    pub last_agc_mode: u32,
    pub last_direct_sampling: u32,
    pub last_offset_tuning: u32,
    pub last_bias_tee: u32,
    pub last_gain_by_index: u32,
    pub last_testmode: u32,
    /// One full `SetIfGain` param per stage (stage in the upper 16
    /// bits), indexed by `stage - 1`; only stages flagged in
    /// `if_gain_mask` are meaningful.
    pub last_if_gain: [u32; RTL_TCP_IF_GAIN_STAGES],
    /// Bit `stage - 1` set once that stage's IF gain has been recorded.
    pub if_gain_mask: u32,
    pub last_rtl_xtal: u32,
    pub last_tuner_xtal: u32,
}

/// Manages available IQ sources and the active source lifecycle.
///
/// Ports SDR++ `SourceManager`.
pub struct SourceManager {
    sources: HashMap<String, Box<dyn Source>>,
    selected: Option<String>,
    running: bool,
}

impl SourceManager {
    /// Create a new empty source manager.
    pub fn new() -> Self {
        Self {
            sources: HashMap::new(),
            selected: None,
            running: false,
        }
    }

    /// Register a source.
    ///
    /// # Errors
    ///
    /// Returns `SourceError` if a source with this name already exists.
    pub fn register(&mut self, source: Box<dyn Source>) -> Result<(), SourceError> {
        let name = source.name().to_string();
        if self.sources.contains_key(&name) {
            return Err(SourceError::OpenFailed(format!(
                "source already registered: {name}"
            )));
        }
        self.sources.insert(name, source);
        Ok(())
    }

    /// Unregister a source by name. Stops it first if running.
    pub fn unregister(&mut self, name: &str) -> Option<Box<dyn Source>> {
        // Stop the source if it's the selected running source
        if self.selected.as_deref() == Some(name) && self.running {
            if let Some(source) = self.sources.get_mut(name)
                && let Err(e) = source.stop()
            {
                tracing::warn!("failed to stop source during unregister: {e}");
            }
            self.running = false;
            self.selected = None;
        } else if self.selected.as_deref() == Some(name) {
            self.selected = None;
        }
        self.sources.remove(name)
    }

    /// Get the names of all registered sources.
    pub fn source_names(&self) -> Vec<&str> {
        self.sources.keys().map(String::as_str).collect()
    }

    /// Select a source by name.
    ///
    /// # Errors
    ///
    /// Returns `SourceError::DeviceNotFound` if the name is not registered.
    pub fn select(&mut self, name: &str) -> Result<(), SourceError> {
        if !self.sources.contains_key(name) {
            return Err(SourceError::DeviceNotFound(name.to_string()));
        }
        // Stop before switching — force running=false even if stop fails
        if self.running && self.selected.as_deref() != Some(name) {
            if let Err(e) = self.stop() {
                tracing::warn!("failed to stop source during reselect: {e}");
            }
            // Ensure running is false regardless of stop() result
            // to prevent state drift
            self.running = false;
        }
        self.selected = Some(name.to_string());
        Ok(())
    }

    /// Get the currently selected source name.
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Start the selected source.
    ///
    /// # Errors
    ///
    /// Returns `SourceError` if no source is selected or start fails.
    pub fn start(&mut self) -> Result<(), SourceError> {
        self.with_selected_source(|source| source.start())?;
        self.running = true;
        Ok(())
    }

    /// Stop the selected source.
    ///
    /// # Errors
    ///
    /// Returns `SourceError` if no source is selected or stop fails.
    pub fn stop(&mut self) -> Result<(), SourceError> {
        self.with_selected_source(|source| source.stop())?;
        self.running = false;
        Ok(())
    }

    /// Tune the selected source.
    ///
    /// # Errors
    ///
    /// Returns `SourceError` if no source is selected or tune fails.
    pub fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
        self.with_selected_source(|source| source.tune(frequency_hz))
    }

    /// Whether a source is currently running.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Helper: look up the selected source and apply a closure.
    fn with_selected_source<F, R>(&mut self, f: F) -> Result<R, SourceError>
    where
        F: FnOnce(&mut dyn Source) -> Result<R, SourceError>,
    {
        let name = self
            .selected
            .as_ref()
            .ok_or(SourceError::NotRunning)?
            .clone();
        let source = self
            .sources
            .get_mut(&name)
            .ok_or(SourceError::DeviceNotFound(name))?;
        f(source.as_mut())
    }
}

impl Default for SourceManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn zero_samples_mean_idle_and_only_nonempty_reads_have_a_count() {
        assert_eq!(ReadOutcome::from_count(0), ReadOutcome::Idle);
        assert_ne!(ReadOutcome::Idle, ReadOutcome::EndOfStream);
        assert_eq!(ReadOutcome::Idle.sample_count(), 0);
        assert_eq!(ReadOutcome::EndOfStream.sample_count(), 0);
        for n in [1, 16_384, usize::MAX] {
            let read = ReadOutcome::from_count(n);
            assert!(matches!(read, ReadOutcome::Samples { count, .. } if count.get() == n));
            assert_eq!(read.sample_count(), n);
        }
    }

    struct MockSource {
        name: String,
        started: bool,
        freq: f64,
    }

    impl MockSource {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_string(),
                started: false,
                freq: 0.0,
            }
        }
    }

    impl Source for MockSource {
        fn name(&self) -> &str {
            &self.name
        }
        fn start(&mut self) -> Result<(), SourceError> {
            self.started = true;
            Ok(())
        }
        fn stop(&mut self) -> Result<(), SourceError> {
            self.started = false;
            Ok(())
        }
        fn tune(&mut self, frequency_hz: f64) -> Result<(), SourceError> {
            self.freq = frequency_hz;
            Ok(())
        }
        fn sample_rates(&self) -> &[f64] {
            &[48_000.0, 2_400_000.0]
        }
        fn sample_rate(&self) -> f64 {
            2_400_000.0
        }
        fn set_sample_rate(&mut self, _rate: f64) -> Result<(), SourceError> {
            Ok(())
        }
        fn read_samples(
            &mut self,
            output: &mut [Complex],
            _max_wait: Duration,
        ) -> Result<ReadOutcome, SourceError> {
            for s in output.iter_mut() {
                *s = Complex::default();
            }
            Ok(ReadOutcome::from_count(output.len()))
        }
        fn set_gain_profile(
            &mut self,
            _manual: bool,
            _gain_tenths: i32,
        ) -> Result<(), SourceError> {
            Ok(())
        }
    }

    #[test]
    fn default_fresh_tune_rejects_without_touching_a_live_source() {
        let mut source = MockSource::new("ordinary tuning only");
        source.start().unwrap();
        source.tune(100_000_000.0).unwrap();
        let prior = source.freq;
        assert!(matches!(
            source.tune_fresh(137_100_000.0),
            Err(SourceError::TuneFailed(_))
        ));
        assert_eq!(source.freq.to_bits(), prior.to_bits());
        assert!(source.started);
        assert_eq!(source.read_segment(), None);
    }

    #[test]
    fn test_register_and_select() {
        let mut mgr = SourceManager::new();
        mgr.register(Box::new(MockSource::new("Test"))).unwrap();
        assert_eq!(mgr.source_names(), vec!["Test"]);
        mgr.select("Test").unwrap();
        assert_eq!(mgr.selected(), Some("Test"));
    }

    #[test]
    fn test_select_not_found() {
        let mut mgr = SourceManager::new();
        assert!(mgr.select("NonExistent").is_err());
    }

    #[test]
    fn test_start_stop() {
        let mut mgr = SourceManager::new();
        mgr.register(Box::new(MockSource::new("Test"))).unwrap();
        mgr.select("Test").unwrap();
        mgr.start().unwrap();
        assert!(mgr.is_running());
        mgr.stop().unwrap();
        assert!(!mgr.is_running());
    }

    #[test]
    fn test_tune() {
        let mut mgr = SourceManager::new();
        mgr.register(Box::new(MockSource::new("Test"))).unwrap();
        mgr.select("Test").unwrap();
        mgr.tune(100_000_000.0).unwrap();
    }

    #[test]
    fn test_start_no_selection() {
        let mut mgr = SourceManager::new();
        assert!(mgr.start().is_err());
    }

    #[test]
    fn test_duplicate_register() {
        let mut mgr = SourceManager::new();
        mgr.register(Box::new(MockSource::new("Test"))).unwrap();
        assert!(mgr.register(Box::new(MockSource::new("Test"))).is_err());
    }

    #[test]
    fn test_unregister() {
        let mut mgr = SourceManager::new();
        mgr.register(Box::new(MockSource::new("Test"))).unwrap();
        mgr.select("Test").unwrap();
        mgr.unregister("Test");
        assert!(mgr.selected().is_none());
        assert_eq!(mgr.source_names(), [] as [&str; 0]);
    }

    #[test]
    fn test_unregister_stops_running_source() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct TrackingSource {
            stopped: Arc<AtomicBool>,
        }
        impl Source for TrackingSource {
            #[allow(clippy::unnecessary_literal_bound)]
            fn name(&self) -> &str {
                "Tracker"
            }
            fn start(&mut self) -> Result<(), SourceError> {
                Ok(())
            }
            fn stop(&mut self) -> Result<(), SourceError> {
                self.stopped.store(true, Ordering::Relaxed);
                Ok(())
            }
            fn tune(&mut self, _: f64) -> Result<(), SourceError> {
                Ok(())
            }
            fn sample_rates(&self) -> &[f64] {
                &[]
            }
            fn sample_rate(&self) -> f64 {
                48_000.0
            }
            fn set_sample_rate(&mut self, _: f64) -> Result<(), SourceError> {
                Ok(())
            }
            fn read_samples(
                &mut self,
                output: &mut [Complex],
                _max_wait: Duration,
            ) -> Result<ReadOutcome, SourceError> {
                for s in output.iter_mut() {
                    *s = Complex::default();
                }
                Ok(ReadOutcome::from_count(output.len()))
            }
            fn set_gain_profile(
                &mut self,
                _manual: bool,
                _gain_tenths: i32,
            ) -> Result<(), SourceError> {
                Ok(())
            }
        }

        let stopped = Arc::new(AtomicBool::new(false));
        let source = TrackingSource {
            stopped: Arc::clone(&stopped),
        };

        let mut mgr = SourceManager::new();
        mgr.register(Box::new(source)).unwrap();
        mgr.select("Tracker").unwrap();
        mgr.start().unwrap();
        assert!(mgr.is_running());

        mgr.unregister("Tracker");
        assert!(
            stopped.load(Ordering::Relaxed),
            "source should have been stopped"
        );
        assert!(!mgr.is_running());
    }
}
