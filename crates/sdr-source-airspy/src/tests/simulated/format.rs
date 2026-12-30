//! A block in a sample format that the adapter did not ask for. The
//! adapter's callback stops the stream for it, and the driver records only
//! that a callback stopped the stream. Every report of that end says what
//! the adapter knows: the format.
use super::*;
use crate::bias::Session;
use crate::rx::Stream;
use libairspy_rs::commands::SampleType;

const PLAYING_HZ: f64 = 100_000_000.0;
const OTHER_HZ: f64 = 107_000_000.0;
/// Index 1 of the R2's rate table, where the receiver starts.
const RATE_HZ: u32 = 2_500_000;
/// Why reception ended, as every report of it says.
const CAUSE: &str = "Airspy RX ended. unexpected sample format";

/// A receiver whose stream a block of 16-bit samples has ended. The driver
/// has recorded the end and has sent its own receiver OFF.
///
/// The adapter asks for `Float32Iq` at every start, and the driver refuses
/// another format while a stream runs. So this run starts without the
/// adapter's own configuration, in the state that only a driver that
/// delivers another format anyway could leave.
fn ended_by_a_format(radio: &SimulatedRadio) -> Result<AirspySource, SourceError> {
    let mut source = closed(radio);
    source.tune(PLAYING_HZ)?;
    let mut device = radio.open();
    device
        .set_sample_type(SampleType::Int16Iq)
        .map_err(|error| SourceError::OpenFailed(error.to_string()))?;
    let (session, stream) =
        Session::new(device, None).start(false, |_| Ok(RATE_HZ), Stream::start)?;
    stream.resume(false);
    source.losses = Arc::clone(stream.losses());
    source.stream = Some(stream);
    source.device = Some(session);
    radio.take_requests();
    radio.queue_blocks(1);
    wait_for_the_readers_off(radio, &source);
    Ok(source)
}

#[test]
fn read_after_a_block_in_another_format_names_the_format() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = ended_by_a_format(&radio)?;
    let (pairs, error) = pairs_before_the_end(&mut source);
    assert_eq!(pairs, 0, "the block is not IQ that the app can use");
    assert_eq!(error.to_string(), format!("read failed: {CAUSE}"));
    // The read has reported the end, so the stop does not repeat it.
    source.stop()
}

#[test]
fn stop_after_a_block_in_another_format_names_the_format() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = ended_by_a_format(&radio)?;
    let error = source.stop().expect_err("the stream had ended");
    assert_eq!(error.to_string(), CAUSE);
    Ok(())
}

/// A tune to the frequency in force asks the stream whether it still runs.
#[test]
fn equivalent_tune_after_a_block_in_another_format_names_the_format() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = ended_by_a_format(&radio)?;
    let error = source.tune(PLAYING_HZ).expect_err("the stream had ended");
    assert_eq!(
        error.to_string(),
        format!("{CAUSE}. Restoring the previous frequency also failed (RX is no longer running)")
    );
    assert_eq!(tunes(&radio), [], "nothing to tune");
    // The tune has reported the end, so the stop does not repeat it.
    source.stop()
}

/// A tune to another frequency stops the run first, and reports how the
/// run had ended.
#[test]
fn tune_after_a_block_in_another_format_names_the_format() -> Result<(), SourceError> {
    let radio = SimulatedRadio::r2();
    let mut source = ended_by_a_format(&radio)?;
    let error = source.tune(OTHER_HZ).expect_err("the stream had ended");
    assert_eq!(
        error.to_string(),
        format!(
            "Could not pause Airspy RX. Restoring the previous frequency also failed ({CAUSE})"
        )
    );
    assert_eq!(tunes(&radio), [], "the receiver is not retuned");
    // The tune has reported the end, so the stop does not repeat it.
    source.stop()
}
