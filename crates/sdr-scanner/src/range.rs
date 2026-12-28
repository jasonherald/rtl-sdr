//! Receiver-independent NFM Range Search settings and displayed RF centers.
//! Parse text once at the UI boundary. Stored settings already use whole Hz.
//! A valid grid says nothing about tuner reach, filter margins or IQ coverage.

use crate::{
    DEFAULT_DWELL_MS, DEFAULT_HANG_MS, DWELL_MAX_MS, DWELL_MIN_MS, HANG_MAX_MS, HANG_MIN_MS,
};
use sdr_types::{NFM_MAX_BANDWIDTH, NFM_MIN_BANDWIDTH};

/// Initial distance between adjacent search centers.
pub const DEFAULT_SPACING_HZ: u32 = 12_500;
/// Initial width of each NFM receive filter.
pub const DEFAULT_BANDWIDTH_HZ: u32 = 12_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

/// Editable settings, separate from the bookmark scanner's configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeSettings {
    pub lower_hz: u64,
    pub upper_hz: u64,
    pub spacing_hz: u32,
    pub bandwidth_hz: u32,
    pub direction: Direction,
    pub dwell_ms: u32,
    pub hang_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RangeError {
    #[error("Enter a valid MHz limit with up to six decimal places")]
    InvalidMhz,
    #[error("Enter a valid kHz value with up to three decimal places")]
    InvalidKhz,
    #[error("The lower limit exceeds the upper limit")]
    Reversed,
    #[error("Channel spacing must be positive")]
    ZeroSpacing,
    #[error("NFM bandwidth must be between {NFM_MIN_BANDWIDTH} and {NFM_MAX_BANDWIDTH} Hz")]
    Bandwidth,
    #[error("Overlapping filters are unsupported. Reduce bandwidth or increase spacing")]
    Overlap,
    #[error("Dwell must be between {DWELL_MIN_MS} and {DWELL_MAX_MS} ms")]
    Dwell,
    #[error("Hang must be between {HANG_MIN_MS} and {HANG_MAX_MS} ms")]
    Hang,
    #[error("Range exceeds the maximum of {} channel centers", u32::MAX)]
    TooManyCenters,
}

impl RangeSettings {
    pub fn new(lower_hz: u64, upper_hz: u64) -> Self {
        Self {
            lower_hz,
            upper_hz,
            spacing_hz: DEFAULT_SPACING_HZ,
            bandwidth_hz: DEFAULT_BANDWIDTH_HZ,
            direction: Direction::Up,
            dwell_ms: DEFAULT_DWELL_MS,
            hang_ms: DEFAULT_HANG_MS,
        }
    }

    /// Validate without clamping, allocating, or changing either endpoint.
    pub fn grid(self) -> Result<FrequencyGrid, RangeError> {
        let span = self
            .upper_hz
            .checked_sub(self.lower_hz)
            .ok_or(RangeError::Reversed)?;
        let steps = span
            .checked_div(u64::from(self.spacing_hz))
            .ok_or(RangeError::ZeroSpacing)?;
        if !(NFM_MIN_BANDWIDTH..=NFM_MAX_BANDWIDTH).contains(&f64::from(self.bandwidth_hz)) {
            return Err(RangeError::Bandwidth);
        }
        if self.bandwidth_hz > self.spacing_hz {
            return Err(RangeError::Overlap);
        }
        if !(DWELL_MIN_MS..=DWELL_MAX_MS).contains(&self.dwell_ms) {
            return Err(RangeError::Dwell);
        }
        if !(HANG_MIN_MS..=HANG_MAX_MS).contains(&self.hang_ms) {
            return Err(RangeError::Hang);
        }
        let count = u32::try_from(steps)
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or(RangeError::TooManyCenters)?;
        Ok(FrequencyGrid {
            settings: self,
            count,
        })
    }
}

/// A nonempty, constant-space grid. Counts fit in `u32` on both 32- and
/// 64-bit systems. Plan bounded receiver windows instead of collecting the
/// entire iterator. Identify channels by displayed Hz, never by visit order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrequencyGrid {
    settings: RangeSettings,
    count: u32,
}

impl FrequencyGrid {
    pub fn settings(self) -> RangeSettings {
        self.settings
    }

    pub fn count(self) -> u32 {
        self.count
    }

    /// Exact center membership, independent of direction and exclusions.
    pub fn contains_hz(self, hz: u64) -> bool {
        let s = self.settings;
        (s.lower_hz..=s.upper_hz).contains(&hz)
            && (hz - s.lower_hz).is_multiple_of(u64::from(s.spacing_hz))
    }

    /// Down traverses the same points, starting at the last aligned center.
    pub fn centers(self) -> impl DoubleEndedIterator<Item = u64> + ExactSizeIterator {
        let s = self.settings;
        (0..self.count).map(move |position| {
            let index = match s.direction {
                Direction::Up => position,
                Direction::Down => self.count - 1 - position,
            };
            // Validation bounds index * spacing by upper - lower.
            s.lower_hz + u64::from(index) * u64::from(s.spacing_hz)
        })
    }
}

pub mod sweep;

/// Convert decimal MHz to whole displayed Hz without floating-point rounding.
pub fn parse_mhz(input: &str) -> Result<u64, RangeError> {
    decimal_hz(input, 6).ok_or(RangeError::InvalidMhz)
}

/// Convert decimal kHz to a whole-Hz spacing or filter width.
pub fn parse_khz(input: &str) -> Result<u32, RangeError> {
    decimal_hz(input, 3)
        .and_then(|hz| u32::try_from(hz).ok())
        .ok_or(RangeError::InvalidKhz)
}

fn decimal_hz(input: &str, places: u32) -> Option<u64> {
    let input = input.trim();
    let (whole, fraction) = match input.split_once('.') {
        Some((_, "")) => return None,
        Some(parts) => parts,
        None => (input, ""),
    };
    let padding = places.checked_sub(u32::try_from(fraction.len()).ok()?)?;
    if whole.is_empty() {
        return None;
    }
    let value = whole
        .bytes()
        .chain(fraction.bytes())
        .try_fold(0_u64, |n, digit| {
            if !digit.is_ascii_digit() {
                return None;
            }
            n.checked_mul(10)?.checked_add(u64::from(digit - b'0'))
        })?;
    value.checked_mul(10_u64.pow(padding))
}

pub mod windows;

#[cfg(test)]
mod tests;
