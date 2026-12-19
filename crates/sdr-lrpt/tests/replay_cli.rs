//! Exercise the replay command without a live satellite pass or a large IQ fixture.

use std::{fs, io, process::Command};

fn check_failure(input: &[u8], mode: &str, code: i32, message: &str) -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let capture = dir.path().join("capture");
    let images = dir.path().join("images");
    fs::write(&capture, input)?;

    let output = Command::new(env!("CARGO_BIN_EXE_sdr-lrpt-replay"))
        .env_remove("SDR_LRPT_DUMP_SYMS")
        .arg(&capture)
        .arg(&images)
        .arg(mode)
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    assert!(stderr.contains(message), "expected {message:?} in {stderr}");
    if images.try_exists()? {
        assert!(fs::read_dir(images)?.next().is_none());
    }
    Ok(())
}

#[test]
fn unknown_mode_is_a_usage_error() -> io::Result<()> {
    check_failure(&[], "invalid", 2, "unknown mode")
}

#[test]
fn rejects_incomplete_iq_sample_after_a_complete_pair() -> io::Result<()> {
    // One complete pair of f32 values followed by an unpaired I value.
    check_failure(&[0; 12], "oqpsk-diff", 1, "4 trailing bytes")
}

#[test]
fn rejects_unpaired_soft_symbol_at_eof() -> io::Result<()> {
    check_failure(&[127, 128, 127], "soft", 1, "odd number of soft bytes")
}

#[test]
fn well_formed_silence_reports_no_signal_in_each_format() -> io::Result<()> {
    check_failure(&[0; 1024], "oqpsk", 1, "no usable signal in the input IQ")?;
    check_failure(
        &[0; 1024],
        "soft-diff",
        1,
        "no usable signal in the soft-symbol input",
    )
}
