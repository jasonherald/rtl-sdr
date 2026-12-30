//! Sample-rate requests: what is refused, and which rate of the receiver's
//! table a request selects.
use super::*;

const PLAYING_HZ: f64 = 100_000_000.0;
/// The R2's rates, in the order of its table.
const R2_RATES_HZ: [u32; 2] = [10_000_000, 2_500_000];
/// As near to one R2 rate as to the other.
const MIDWAY_HZ: f64 = 6_250_000.0;

/// Values that are not a sample rate.
const NOT_RATES: [f64; 5] = [
    f64::NAN,
    f64::INFINITY,
    f64::NEG_INFINITY,
    0.0,
    -2_500_000.0,
];

#[test]
fn a_rate_that_is_not_a_positive_number_is_refused_open_or_closed() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut stopped = closed(&radio);
    let chosen = stopped.sample_rate();
    let mut running = playing(&radio, PLAYING_HZ)?;
    let applied = running.sample_rate();
    for rate in NOT_RATES {
        for (source, held) in [(&mut stopped, chosen), (&mut running, applied)] {
            let result = source.set_sample_rate(rate);
            assert!(
                matches!(result, Err(SourceError::InvalidParameter(_))),
                "{rate}: {result:?}"
            );
            assert_eq!(source.sample_rate(), held, "{rate}");
        }
    }
    assert_eq!(radio.requests(), [], "nothing may reach the receiver");
    assert_same_stream(&mut running)?;
    running.stop()
}

/// A request that is as near to one rate as to another selects the one
/// that the receiver lists first, whichever of them is the higher.
#[test]
fn a_request_midway_between_two_rates_selects_the_first_in_table_order() -> Result<(), SourceError>
{
    let [first, second] = R2_RATES_HZ;
    for table in [[first, second], [second, first]] {
        let radio = SimulatedRadio::builder().samplerates(table).build();
        let [listed_first, listed_second] = table.map(f64::from);

        // At Play.
        let mut source = closed(&radio);
        source.set_sample_rate(MIDWAY_HZ)?;
        source.start()?;
        assert_eq!(rate_indices(&radio), [0], "{table:?}");
        assert_eq!(source.sample_rate(), listed_first, "{table:?}");

        // On a receiver that is playing at the other rate.
        source.set_sample_rate(listed_second)?;
        assert_eq!(source.sample_rate(), listed_second, "{table:?}");
        radio.take_requests();
        source.set_sample_rate(MIDWAY_HZ)?;
        assert_eq!(rate_indices(&radio), [0], "{table:?}");
        assert_eq!(source.sample_rate(), listed_first, "{table:?}");
        source.stop()?;
    }
    Ok(())
}
