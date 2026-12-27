//! NFM bookmark fixture shared by the RF, frontend and squelch replays.

use sdr_scanner::{ChannelKey, DEFAULT_DWELL_MS, DEFAULT_HANG_MS, ScannerChannel};
use sdr_types::DemodMode;

const BANDWIDTH_HZ: f64 = 12_500.0;
pub const CENTER: u64 = 146_000_000;

pub fn channel(name: &str, offset: impl Into<i64>) -> ScannerChannel {
    ScannerChannel {
        key: ChannelKey {
            name: name.into(),
            frequency_hz: CENTER.strict_add_signed(offset.into()),
        },
        demod_mode: DemodMode::Nfm,
        bandwidth: BANDWIDTH_HZ,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: DEFAULT_DWELL_MS,
        hang_ms: DEFAULT_HANG_MS,
    }
}
