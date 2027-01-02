//! Tune, converter and rate changes on a receiver that is playing. A change
//! restarts RX on the same handle. A failed one restores the previous
//! setting, also with a new run.
use super::*;
use crate::tests::logged::logged;

const PLAYING_HZ: f64 = 100_000_000.0;
/// Rounds to the same tuner hertz as `PLAYING_HZ`.
const SAME_HERTZ: f64 = PLAYING_HZ + 0.25;

/// One live change, with the setting before and after it.
struct Change {
    name: &'static str,
    command: Command,
    apply: fn(&mut AirspySource) -> Result<(), SourceError>,
    /// The setting as the source holds it.
    held: fn(&AirspySource) -> f64,
    held_values: [f64; 2],
    /// The setting as the receiver was sent it.
    sent: fn(&SimulatedRadio) -> Vec<u32>,
    sent_values: [u32; 2],
    /// Blocks that the new run drops at the rate after the change.
    settling: usize,
}

const CHANGES: [Change; 3] = [
    Change {
        name: "tune",
        command: Command::SetFreq,
        apply: |source| source.tune(107_000_000.0),
        held: |source| source.frequency,
        held_values: [PLAYING_HZ, 107_000_000.0],
        sent: tunes,
        sent_values: [100_000_000, 107_000_000],
        settling: SETTLING_BLOCKS,
    },
    Change {
        name: "converter offset",
        command: Command::SetFreq,
        apply: |source| source.set_converter_offset(120_000_000.0),
        held: |source| source.converter_offset_hz,
        held_values: [0.0, 120_000_000.0],
        sent: tunes,
        sent_values: [100_000_000, 220_000_000],
        settling: SETTLING_BLOCKS,
    },
    Change {
        name: "sample rate",
        command: Command::SetSamplerate,
        apply: |source| source.set_sample_rate(10_000_000.0),
        held: |source| source.sample_rate,
        held_values: [2_500_000.0, 10_000_000.0],
        // The R2 lists 10 MSPS first.
        sent: rate_indices,
        sent_values: [1, 0],
        // 10 ms at 10 MSPS is more than one block.
        settling: SETTLING_BLOCKS + 1,
    },
];

#[test]
fn adapter_commits_only_successful_changes_and_discards_stale_iq_on_rollback()
-> Result<(), SourceError> {
    for change in CHANGES {
        for fail in [false, true] {
            let case = format!("{}, failing: {fail}", change.name);
            let radio = SimulatedRadio::r2();
            let mut source = playing(&radio, PLAYING_HZ)?;
            if fail {
                radio.fail_next(change.command, TransferError::Stall);
            }
            assert_eq!((change.apply)(&mut source).is_err(), fail, "{case}");
            let [held_before, held_after] = change.held_values;
            let [sent_before, sent_after] = change.sent_values;
            let (held, sent, settling) = if fail {
                (held_before, vec![sent_after, sent_before], SETTLING_BLOCKS)
            } else {
                (held_after, vec![sent_after], change.settling)
            };
            assert_eq!((change.held)(&source), held, "{case}");
            assert_eq!((change.sent)(&radio), sent, "{case}");
            // The new run settles by this rate, and the next change
            // restarts from it. A request for the setting that is in force
            // sends nothing and returns it.
            let tuned = source.tuned()?;
            let running = source.change_if_open(tuned, tuned)?.expect("open");
            assert_eq!(f64::from(running), source.sample_rate, "{case}");
            // `playing` left IQ unread. This asserts that none of it is
            // read, before it feeds the new run.
            receive_after(&radio, &mut source, settling)?;
            source.stop()?;
        }
    }
    Ok(())
}

#[test]
fn adapter_preserves_effective_rate_and_iq_on_equivalent_requests() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, PLAYING_HZ)?;
    source.tune(PLAYING_HZ)?;
    source.set_converter_offset(0.0)?;
    // The nearest rate of the table is the one that is running.
    source.set_sample_rate(2_400_000.0)?;
    assert_eq!(source.sample_rate(), 2_500_000.0);
    assert_eq!(radio.requests(), [], "nothing to change");
    assert_same_stream(&mut source)?;
    source.stop()
}

/// A display frequency that rounds to the tuner hertz in force is the same
/// tuner frequency, and so the same request. The receiver is not asked
/// again, and the run goes on.
#[test]
fn tune_within_the_same_hertz_does_not_restart_the_stream() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = playing(&radio, PLAYING_HZ)?;
    source.tune(SAME_HERTZ)?;
    assert_eq!(tunes(&radio), [], "the tuner frequency is the same");
    assert_same_stream(&mut source)?;
    assert_eq!(source.frequency, SAME_HERTZ);
    source.stop()
}

/// The stream was down between the two. Only this line says that it is up
/// again, and with what.
#[test]
fn a_failed_change_logs_the_setting_that_is_in_force_again() -> Result<(), SourceError> {
    let expected = [
        (
            "tune",
            "tuner_hz requested=107000000.0 in_force=100000000.0",
        ),
        (
            "converter offset",
            "tuner_hz requested=220000000.0 in_force=100000000.0",
        ),
        (
            "sample rate",
            "sample_rate_hz requested=10000000.0 in_force=2500000.0",
        ),
    ];
    for (change, (name, values)) in CHANGES.into_iter().zip(expected) {
        assert_eq!(change.name, name);
        let radio = SimulatedRadio::r2();
        let mut source = playing(&radio, PLAYING_HZ)?;
        radio.fail_next(change.command, TransferError::Stall);
        let (result, mut lines) = logged(|| (change.apply)(&mut source));
        assert!(result.is_err());
        lines.retain(|line| line.contains("previous setting restored"));
        let (setting, values) = values.split_once(' ').expect("a name and its values");
        let line =
            format!("DEBUG message=previous setting restored setting=\"{setting}\" {values}");
        assert_eq!(lines, [line], "{name}");
    }
    Ok(())
}
