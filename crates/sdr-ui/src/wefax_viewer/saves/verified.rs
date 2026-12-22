//! Validate a history row on the worker thread before displaying the PNG
//! in a separate window. The history retains only metadata and a digest.

use gtk4::glib;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub(crate) enum OpenChartError {
    #[error("Could not read the saved PNG. {0}")]
    Read(#[from] io::Error),
    #[error("Could not verify the saved PNG.")]
    Unverified,
    #[error("The saved PNG has changed or been replaced.")]
    Changed,
    #[error("Could not run the saved PNG check.")]
    Worker,
    #[error("Could not decode the saved PNG. {0}")]
    Decode(#[from] glib::Error),
}

/// Digest the bytes Cairo writes without buffering or rereading the PNG.
/// The viewer uses the same writer to collect the verified PNG.
pub(super) struct PngWriter<W> {
    output: W,
    checksum: Option<glib::Checksum>,
}

impl<W> PngWriter<W> {
    pub(super) fn new(output: W) -> Self {
        Self {
            output,
            checksum: glib::Checksum::new(glib::ChecksumType::Sha256),
        }
    }

    pub(super) fn digest(self) -> Option<Vec<u8>> {
        self.checksum.map(glib::Checksum::digest)
    }
}

impl<W: Write> Write for PngWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.output.write(bytes)?;
        if let Some(checksum) = &mut self.checksum {
            checksum.update(&bytes[..written]);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

#[derive(Clone)]
pub(crate) struct PublishedChart {
    pub(crate) path: PathBuf,
    pub(crate) sequence: u64,
    pub(super) original: Option<Metadata>,
    pub(super) digest: Option<Vec<u8>>,
}

impl PublishedChart {
    /// Return the exact bytes checked here. Nothing downstream reopens
    /// the pathname, even if a different file replaces this chart.
    pub(crate) fn verified_png(self) -> Result<Vec<u8>, OpenChartError> {
        let original = self.original.ok_or(OpenChartError::Unverified)?;
        let expected = self.digest.ok_or(OpenChartError::Unverified)?;
        // A replaced path could be a FIFO with no writer. Open without
        // waiting, then check the descriptor we will actually read.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
            .open(&self.path)?;
        check_identity(&file.metadata()?, &original)?;
        let mut file = file.take(original.len());
        let mut bytes = Vec::new();
        let mut writer = PngWriter::new(&mut bytes);
        io::copy(&mut file, &mut writer)?;
        if writer.digest().ok_or(OpenChartError::Unverified)? != expected {
            return Err(OpenChartError::Changed);
        }
        check_identity(&std::fs::symlink_metadata(&self.path)?, &original)?;
        Ok(bytes)
    }
}

fn check_identity(current: &Metadata, original: &Metadata) -> Result<(), OpenChartError> {
    if !current.is_file()
        || current.dev() != original.dev()
        || current.ino() != original.ino()
        || current.len() != original.len()
        || current.mtime() != original.mtime()
        || current.mtime_nsec() != original.mtime_nsec()
    {
        return Err(OpenChartError::Changed);
    }
    Ok(())
}
