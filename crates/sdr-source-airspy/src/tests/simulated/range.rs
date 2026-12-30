//! A frequency the tuner cannot reach is refused before anything is sent
//! to the receiver (#1098).
use super::*;

const SHORTWAVE_HZ: f64 = 8_080_000.0;
const SPYVERTER_HZ: f64 = 120_000_000.0;

/// The refusal, after checking that the receiver heard nothing about it.
fn refused(radio: &SimulatedRadio, result: Result<(), SourceError>) -> String {
    assert!(
        matches!(result, Err(SourceError::OutOfTunerRange(_))),
        "expected an out-of-range refusal, got {result:?}"
    );
    assert_eq!(radio.requests(), [], "nothing may reach the receiver");
    result.expect_err("refused").to_string()
}

#[test]
fn tune_below_the_lower_limit_is_refused_before_rx_restarts() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 100_000_000.0)?;
    let text = refused(&radio, source.tune(SHORTWAVE_HZ));
    assert!(text.contains("below this Airspy's 24 MHz limit"), "{text}");
    assert_eq!(source.frequency, 100_000_000.0);
    assert_same_stream(&mut source)?;
    source.stop()
}

#[test]
fn the_tuner_accepts_24_mhz_up_to_but_not_including_1900_mhz() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 100_000_000.0)?;
    for outside in [23_999_999.0, 1_900_000_000.0, 4_000_000_000.0, -1.0, 5e9] {
        refused(&radio, source.tune(outside));
    }
    // 1.8 GHz is above the documented 1.75 GHz and inside what airspy_rx accepts.
    let inside = [24_000_000, 1_800_000_000, 1_899_999_999];
    for hz in inside {
        source.tune(f64::from(hz))?;
    }
    assert_eq!(tunes(&radio), inside);
    source.stop()
}

#[test]
fn tune_with_converter_offset_inside_range_is_accepted() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 100_000_000.0)?;
    source.set_converter_offset(SPYVERTER_HZ)?;
    source.tune(SHORTWAVE_HZ)?;
    assert_eq!(tunes(&radio), [220_000_000, 128_080_000]);
    source.stop()
}

#[test]
fn converter_offset_that_moves_the_current_frequency_out_of_range_is_refused_and_not_retained()
-> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 100_000_000.0)?;
    let text = refused(&radio, source.set_converter_offset(-90_000_000.0));
    assert!(text.contains("is 10.000 MHz at the Airspy"), "{text}");
    assert_eq!(source.converter_offset_hz, 0.0);
    assert_same_stream(&mut source)?;
    source.tune(101_000_000.0)?;
    assert_eq!(tunes(&radio), [101_000_000]);
    source.stop()
}

#[test]
fn fractional_hertz_round_to_nearest() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 100_000_000.0)?;
    source.tune(100_000_000.6)?;
    source.tune(23_999_999.5)?;
    source.tune(1_899_999_999.4)?;
    assert_eq!(tunes(&radio), [100_000_001, 24_000_000, 1_899_999_999]);
    source.stop()
}

#[test]
fn a_fraction_that_rounds_out_of_the_range_is_refused_with_the_limit_it_crosses()
-> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 100_000_000.0)?;
    let text = refused(&radio, source.tune(1_899_999_999.6));
    assert!(
        text.contains("1900.000 MHz is at or above this Airspy's 1900 MHz limit"),
        "{text}"
    );
    let text = refused(&radio, source.tune(23_999_999.4));
    assert!(
        text.contains("23.999999 MHz is below this Airspy's 24 MHz limit"),
        "{text}"
    );
    assert_same_stream(&mut source)?;
    source.stop()
}

#[test]
fn tune_fresh_outside_the_range_is_refused_before_rx_restarts() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, 146_000_000.0)?;
    refused(&radio, source.tune_fresh(SHORTWAVE_HZ));
    assert_eq!(source.frequency, 146_000_000.0);
    assert_same_stream(&mut source)?;
    source.stop()
}

#[test]
fn play_with_an_out_of_range_frequency_fails_before_the_device_is_opened() {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    // Chosen while stopped: a closed source only stores it.
    source.tune(SHORTWAVE_HZ).expect("stored");
    // Opening the device would already send requests.
    let text = refused(&radio, source.start());
    assert!(text.contains("below this Airspy's 24 MHz limit"), "{text}");
    assert!(source.device.is_none() && source.stream.is_none());
    assert!(source.gain.confirmed.is_none());
}

#[test]
fn play_with_a_shortwave_frequency_and_a_converter_offset_starts() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    // The order in which Play stages them: frequency first, offset second.
    source.tune(SHORTWAVE_HZ)?;
    source.set_converter_offset(SPYVERTER_HZ)?;
    source.start()?;
    assert_eq!(tunes(&radio), [128_080_000]);
    receive(&radio, &mut source)?;
    source.stop()
}

#[test]
fn a_value_that_is_not_a_frequency_is_an_invalid_parameter_open_or_closed()
-> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut stopped = closed(&radio);
    let mut running = playing(&radio, 100_000_000.0)?;
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for source in [&mut stopped, &mut running] {
            assert!(matches!(
                source.tune(value),
                Err(SourceError::InvalidParameter(_))
            ));
            assert!(matches!(
                source.set_converter_offset(value),
                Err(SourceError::InvalidParameter(_))
            ));
            assert_eq!(source.frequency, 100_000_000.0);
            assert_eq!(source.converter_offset_hz, 0.0);
        }
    }
    assert_eq!(radio.requests(), []);
    running.stop()
}

/// A closed source only stores the pair. Play stages the frequency before
/// the offset, so it cannot hold either half to the tuner's range. It
/// refuses only a sum that no request to a receiver could carry: one
/// below zero, or above the largest `u32`.
#[test]
fn a_closed_source_stores_every_sum_that_is_a_u32_hertz_value_and_refuses_the_rest() {
    let largest = f64::from(u32::MAX);
    let radio = SimulatedRadio::r2();
    let mut source = closed(&radio);
    for stored in [0.0, largest] {
        source.tune(stored).expect("stored");
        assert_eq!(source.frequency, stored);
    }
    source.tune(0.0).expect("stored");
    for display_hz in [largest + 1.0, -1.0] {
        refused(&radio, source.tune(display_hz));
        assert_eq!(source.frequency, 0.0, "{display_hz}");
    }
    // A sum below zero, reached through the converter offset.
    refused(&radio, source.set_converter_offset(-1.0));
    assert_eq!(source.converter_offset_hz, 0.0);
}
