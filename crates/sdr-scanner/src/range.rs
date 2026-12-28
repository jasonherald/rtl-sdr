//! Receiver-independent NFM Range Search settings and displayed RF centers.
//! Parse text once at the UI boundary. Stored settings already use whole Hz.
//! A valid grid says nothing about tuner reach, filter margins or IQ coverage.

pub use sdr_types::range::{
    DEFAULT_BANDWIDTH_HZ, DEFAULT_SPACING_HZ, Direction, FrequencyGrid, RangeError, RangeSettings,
};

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
