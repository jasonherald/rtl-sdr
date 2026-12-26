//! Checked PNG encoding for LRPT channels, composites and SSTV images.
//! Validate before opening the destination, then write to a file or an
//! existing staging handle owned by the recorder.

use std::io::{self, Write};
use std::path::Path;

use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

use super::composite::{ChannelBuffer, IMAGE_WIDTH, ImageAssembler};

/// Errors from PNG export. Typed (not `String`) so callers can
/// pattern-match each kind — useful for the live-viewer UI to
/// surface "no signal yet" (`EmptyChannel`) differently from
/// "disk write failed" (`Save`).
#[derive(Debug, thiserror::Error)]
pub enum PngExportError {
    /// The requested channel buffer is empty (no scan lines).
    /// Common during the first second of a new pass before any
    /// VCDU has been decoded.
    #[error("channel has no scan lines")]
    EmptyChannel,
    /// One or more of the requested composite channels is missing
    /// from the assembler or has zero scan lines. Surfaced when
    /// the user picks an RGB triple before all three channels
    /// have any data.
    #[error("composite unavailable: missing or empty channels")]
    CompositeUnavailable,
    /// The pixel buffer's length doesn't match the requested
    /// `width × height × channels`.
    /// Indicates an internal bug — should never surface to a
    /// user.
    #[error("buffer size mismatch")]
    BufferSizeMismatch,
    /// PNG dimensions must both be nonzero.
    #[error("PNG width and height must be nonzero")]
    ZeroSized,
    /// PNG dimensions are at most 31 bits. The byte count must fit in memory.
    #[error("PNG dimension {dim} = {value} is too large")]
    DimensionTooLarge { dim: &'static str, value: usize },
    /// The underlying [`image::ImageError`] from the encoder /
    /// filesystem write. Source preserved so callers can dig
    /// into the wrapped I/O or format error.
    #[error("png save: {0}")]
    Save(#[from] image::ImageError),
}

// The PNG backend writes the final IEND chunk in Drop, where a write
// error can be discarded. Remember failures so a short file cannot be
// published as a successful pass, even when the subsequent flush succeeds.
struct CheckedWriter<W> {
    inner: W,
    failure: Option<io::ErrorKind>,
}

impl<W: Write> Write for CheckedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = self.inner.write(buf);
        match &result {
            Err(e) if e.kind() != io::ErrorKind::Interrupted => self.failure = Some(e.kind()),
            Ok(0) if !buf.is_empty() => self.failure = Some(io::ErrorKind::WriteZero),
            _ => {}
        }
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(kind) = self.failure {
            return Err(kind.into());
        }
        self.inner.flush()
    }
}

/// A validated, tightly packed 8-bit image. The pixel slice stays borrowed
/// through encoding, including when the destination is a staged pass file.
#[derive(Debug)]
pub struct PngImage<'a> {
    pixels: &'a [u8],
    width: u32,
    height: u32,
    color: ExtendedColorType,
}

impl<'a> PngImage<'a> {
    /// Interleaved red, green and blue samples in row-major order.
    ///
    /// # Errors
    /// Rejects zero or excessive dimensions and incomplete or extra pixels.
    pub fn rgb(width: usize, height: usize, pixels: &'a [u8]) -> Result<Self, PngExportError> {
        Self::new(width, height, pixels, ExtendedColorType::Rgb8)
    }

    /// RGB with straight alpha, including transparent unwritten SSTV rows.
    ///
    /// # Errors
    /// Rejects zero or excessive dimensions and incomplete or extra pixels.
    pub fn rgba(width: usize, height: usize, pixels: &'a [u8]) -> Result<Self, PngExportError> {
        Self::new(width, height, pixels, ExtendedColorType::Rgba8)
    }

    /// One intensity byte per pixel.
    ///
    /// # Errors
    /// Rejects zero or excessive dimensions and incomplete or extra pixels.
    pub fn greyscale(
        width: usize,
        height: usize,
        pixels: &'a [u8],
    ) -> Result<Self, PngExportError> {
        Self::new(width, height, pixels, ExtendedColorType::L8)
    }

    fn new(
        width: usize,
        height: usize,
        pixels: &'a [u8],
        color: ExtendedColorType,
    ) -> Result<Self, PngExportError> {
        if width == 0 || height == 0 {
            return Err(PngExportError::ZeroSized);
        }
        let dimension = |dim, value| {
            u32::try_from(value)
                .ok()
                .filter(|&n| i32::try_from(n).is_ok())
                .ok_or(PngExportError::DimensionTooLarge { dim, value })
        };
        let w = dimension("width", width)?;
        let h = dimension("height", height)?;
        let expected = width
            .checked_mul(height)
            .and_then(|count| count.checked_mul(usize::from(color.channel_count())))
            .ok_or(PngExportError::DimensionTooLarge {
                dim: "byte count",
                value: usize::MAX,
            })?;
        if expected != pixels.len() {
            return Err(PngExportError::BufferSizeMismatch);
        }
        Ok(Self {
            width: w,
            height: h,
            pixels,
            color,
        })
    }

    /// Encode and flush before a caller publishes the destination.
    ///
    /// # Errors
    /// Returns [`PngExportError::Save`] on an encoder or write failure.
    pub fn write_to(&self, writer: impl Write) -> Result<(), PngExportError> {
        let mut output = CheckedWriter {
            inner: writer,
            failure: None,
        };
        PngEncoder::new(&mut output).write_image(
            self.pixels,
            self.width,
            self.height,
            self.color,
        )?;
        output.flush().map_err(image::ImageError::IoError)?;
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<(), PngExportError> {
        let file = std::fs::File::create(path).map_err(image::ImageError::IoError)?;
        self.write_to(file)
    }
}

/// Save one channel's accumulated image to a grayscale PNG.
///
/// # Errors
///
/// - [`PngExportError::EmptyChannel`] if the channel has no
///   scan lines yet.
/// - [`PngExportError::BufferSizeMismatch`] if the channel's
///   internal pixel buffer length doesn't match
///   `lines × IMAGE_WIDTH` (internal bug).
/// - [`PngExportError::Save`] wrapping the underlying
///   [`image::ImageError`] from the PNG encoder or filesystem.
pub fn save_channel(path: &Path, channel: &ChannelBuffer) -> Result<(), PngExportError> {
    if channel.lines == 0 {
        return Err(PngExportError::EmptyChannel);
    }
    PngImage::greyscale(IMAGE_WIDTH, channel.lines, &channel.pixels)?.save(path)
}

/// Save the RGB composite to a PNG.
///
/// # Errors
///
/// - [`PngExportError::CompositeUnavailable`] if any of the
///   three requested channels is missing from the assembler or
///   has zero scan lines.
/// - [`PngExportError::BufferSizeMismatch`] if the composite
///   buffer length doesn't match the expected
///   `width × height × 3` (internal bug).
/// - [`PngExportError::Save`] wrapping the underlying
///   [`image::ImageError`] from the PNG encoder or filesystem.
pub fn save_composite(
    path: &Path,
    assembler: &ImageAssembler,
    r_apid: u16,
    g_apid: u16,
    b_apid: u16,
) -> Result<(), PngExportError> {
    let (w, h, rgb) = assembler
        .composite_rgb(r_apid, g_apid, b_apid)
        .ok_or(PngExportError::CompositeUnavailable)?;
    PngImage::rgb(w, h, &rgb)?.save(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// APID used in the round-trip save tests. Matches the
    /// AVHRR convention (64 = first channel) used elsewhere in
    /// the test suite.
    const APID_R: u16 = 64;
    const APID_G: u16 = 65;
    const APID_B: u16 = 66;

    /// Number of scan lines pushed in the round-trip tests.
    /// Small enough to keep the test fast; large enough that the
    /// PNG actually has multi-row content to verify against.
    const TEST_N_LINES: usize = 5;

    /// Per-channel grayscale fill values for the composite test.
    /// Distinct values so a regression that mismatched channel
    /// ordering would fail the byte-equality check.
    const FILL_R: u8 = 100;
    const FILL_G: u8 = 150;
    const FILL_B: u8 = 200;

    #[test]
    fn save_channel_round_trips_grayscale() {
        let mut cb = ChannelBuffer::new();
        for _ in 0..TEST_N_LINES {
            cb.push_line(&vec![128_u8; IMAGE_WIDTH]);
        }
        let dir = tempfile::tempdir().expect("test directory");
        let tmp = dir.path().join("channel.png");
        save_channel(&tmp, &cb).expect("save");
        let decoded = image::open(&tmp).expect("read back").into_luma8();
        assert_eq!(decoded.into_raw(), cb.pixels);
    }

    #[test]
    fn save_channel_rejects_empty_buffer() {
        let cb = ChannelBuffer::new();
        let tmp = std::env::temp_dir().join("test_lrpt_empty.png");
        let result = save_channel(&tmp, &cb);
        assert!(
            matches!(result, Err(PngExportError::EmptyChannel)),
            "empty buffer must return EmptyChannel, got {result:?}"
        );
    }

    #[test]
    fn save_composite_round_trips_rgb_in_channel_order() {
        let mut a = ImageAssembler::new();
        for _ in 0..TEST_N_LINES {
            a.push_line(APID_R, &vec![FILL_R; IMAGE_WIDTH]);
            a.push_line(APID_G, &vec![FILL_G; IMAGE_WIDTH]);
            a.push_line(APID_B, &vec![FILL_B; IMAGE_WIDTH]);
        }
        let dir = tempfile::tempdir().expect("test directory");
        let tmp = dir.path().join("composite.png");
        save_composite(&tmp, &a, APID_R, APID_G, APID_B).expect("save");
        let decoded = image::open(&tmp).expect("read back").into_rgb8();
        assert!(decoded.pixels().all(|p| p.0 == [FILL_R, FILL_G, FILL_B]));
    }

    #[test]
    fn save_composite_rejects_missing_channel() {
        // Only push two of the three requested channels — the
        // composite call should surface CompositeUnavailable
        // (not a panic, not a generic IO error). This is the UI
        // path's "user picked RGB before all three channels had
        // data" case.
        let mut a = ImageAssembler::new();
        a.push_line(APID_R, &vec![FILL_R; IMAGE_WIDTH]);
        a.push_line(APID_G, &vec![FILL_G; IMAGE_WIDTH]);
        let tmp = std::env::temp_dir().join("test_lrpt_missing_channel.png");
        let result = save_composite(&tmp, &a, APID_R, APID_G, APID_B);
        assert!(
            matches!(result, Err(PngExportError::CompositeUnavailable)),
            "missing channel must return CompositeUnavailable, got {result:?}"
        );
    }

    #[test]
    fn save_channel_propagates_io_failure_as_save_variant() {
        // Path inside a non-existent directory tree without
        // create_dir_all — the underlying image crate surfaces
        // an io error. We just want to confirm it lands in the
        // Save variant (preserving the source) and not in any
        // other branch.
        let mut cb = ChannelBuffer::new();
        cb.push_line(&vec![1_u8; IMAGE_WIDTH]);
        let bad_path = std::path::PathBuf::from(
            "/nonexistent-directory-for-lrpt-png-save-test/should-fail.png",
        );
        let result = save_channel(&bad_path, &cb);
        assert!(
            matches!(result, Err(PngExportError::Save(_))),
            "io failure must land in Save variant, got {result:?}"
        );
    }

    #[test]
    fn png_rejects_bad_geometry_before_encoding() {
        for (w, h) in [(0, 1), (1, 0)] {
            assert!(matches!(
                PngImage::rgb(w, h, &[1]),
                Err(PngExportError::ZeroSized)
            ));
        }
        for (w, h) in [(usize::MAX, 2), (2, usize::MAX)] {
            assert!(matches!(
                PngImage::rgb(w, h, &[]),
                Err(PngExportError::DimensionTooLarge { .. })
            ));
        }
        for len in [5, 7] {
            assert!(matches!(
                PngImage::rgb(2, 1, &[0; 7][..len]),
                Err(PngExportError::BufferSizeMismatch)
            ));
        }
    }

    #[test]
    fn png_writes_to_an_existing_stream_and_reports_flush_errors() {
        struct FailedFlush;
        impl Write for FailedFlush {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("flush failed"))
            }
        }
        let pixels = [1, 2, 3, 4, 5, 6];
        let frame = PngImage::rgb(1, 2, &pixels).expect("valid geometry");
        let mut bytes = Vec::new();
        frame.write_to(&mut bytes).expect("memory writer");
        let png = image::load_from_memory(&bytes).expect("decode").into_rgb8();
        assert_eq!(png.dimensions(), (1, 2));
        assert_eq!(png.into_raw(), pixels);
        // A bounded writer that runs out of space on the last byte of IEND.
        let mut short = vec![0; bytes.len() - 1];
        assert!(matches!(
            frame.write_to(short.as_mut_slice()),
            Err(PngExportError::Save(_))
        ));
        assert!(matches!(
            frame.write_to(FailedFlush),
            Err(PngExportError::Save(_))
        ));
    }

    #[test]
    fn malformed_grayscale_does_not_truncate_an_existing_file() {
        let dir = tempfile::tempdir().expect("test directory");
        let path = dir.path().join("original.png");
        std::fs::write(&path, b"existing").expect("sentinel");
        let mut channel = ChannelBuffer::new();
        channel.push_line(&[1; IMAGE_WIDTH]);
        channel.pixels.push(2);
        assert!(matches!(
            save_channel(&path, &channel),
            Err(PngExportError::BufferSizeMismatch)
        ));
        assert_eq!(std::fs::read(path).expect("sentinel"), b"existing");
    }

    #[test]
    fn error_display_strings_are_human_readable() {
        // CR pattern: error variants have stable, descriptive
        // messages. Pin the strings so a future refactor that
        // accidentally swaps them in the `#[error(...)]` attrs
        // fails a test rather than silently rewording the UI.
        assert_eq!(
            format!("{}", PngExportError::EmptyChannel),
            "channel has no scan lines"
        );
        assert_eq!(
            format!("{}", PngExportError::CompositeUnavailable),
            "composite unavailable: missing or empty channels"
        );
        assert_eq!(
            format!("{}", PngExportError::BufferSizeMismatch),
            "buffer size mismatch"
        );
    }
}
