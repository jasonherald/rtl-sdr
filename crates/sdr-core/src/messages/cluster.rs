//! Cluster scanner commands and status for the panel and engine clients.

use super::SourceSelectionId;
use sdr_scanner::ScannerChannel;
use sdr_types::Stereo;
use std::sync::mpsc::{Sender, SyncSender};

/// The panel never uses a snapshot index to look up a possibly edited bookmark.
/// The dial stays on the parked manual tune while the scanner reports its window.
#[derive(Debug, PartialEq)]
pub enum ClusterStatus {
    Window {
        index: usize,
        total: usize,
        center_hz: u64,
        dwell_only: bool,
    },
    Owner(Option<(sdr_scanner::ChannelKey, f64)>),
    Sequential(String),
    Stopped,
    Failed(String),
}

/// Local Airspy or RTL-SDR only. RTL-SDR starts a fresh USB stream and
/// ends the window if a retry or full reader queue makes IQ continuity
/// uncertain. Other sources must use sequential scan.
/// Send one resolved, unlocked snapshot per session. Use fresh reply
/// channels per request so stale events cannot affect the next session.
/// Stop via `UiToDsp::SetScannerEnabled(false)`. Changes to the tuning,
/// gates or bookmark list end the window and require a fresh snapshot.
#[derive(Debug)]
pub struct ClusterWindowRequest {
    pub source_id: SourceSelectionId,
    /// Must match the current receiver center in display RF coordinates.
    pub center_hz: u64,
    /// Unusable bandwidth on each side of the current capture.
    pub edge_guard_hz: u32,
    pub channels: Vec<ScannerChannel>,
    pub priority_interruption: bool,
    pub events: Sender<ClusterEvent>,
    /// Optional bounded, pre-volume speech feed for engine clients.
    pub speech: Option<SyncSender<ClusterSpeech>>,
}

#[derive(Debug, PartialEq)]
pub enum ClusterEvent {
    Started {
        effective_rate_hz: f64,
        dwell_only: bool,
    },
    /// Confirmed visit for `StartClusterScan`, including the first one.
    /// Zero-based index in center order. This does not grant audio ownership.
    Window {
        index: usize,
        total: usize,
        center_hz: u64,
    },
    /// Index in this request's snapshot. Never a provisional candidate.
    Owner(Option<usize>),
    Rejected(String),
    Stopped,
    Failed(String),
}

/// Confirmed pre-volume stereo at 48 kHz. Split recognition segments on
/// owner changes or noncontiguous sample ranges, including queue overflow.
/// The half-open range counts settled IQ across the session. It never
/// restarts at zero on a new window and excludes discarded read tails.
#[derive(Debug)]
pub struct ClusterSpeech {
    pub channel_index: usize,
    pub samples: std::ops::Range<u64>,
    pub audio: arrayvec::ArrayVec<Stereo, { Self::MAX_FRAMES }>,
}

impl ClusterSpeech {
    // 24 ms at the 50 kHz NFM IF plus resampler headroom. Check the
    // actual window bound before tuning. Keep the bounded queue inline
    // so a full speech queue never allocates a packet on the DSP thread.
    pub(crate) const MAX_FRAMES: usize = 1_280;
}
