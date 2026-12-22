//! Validate a history row on the worker thread before handing its path
//! to the desktop viewer. No file handles or full-size images are retained.

use gtk4::glib;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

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
    #[error("Could not start the image viewer. {0}")]
    Launch(#[from] glib::Error),
}

/// Digest the bytes Cairo writes without buffering or rereading the PNG.
/// The launch check uses the same writer with a sink on the worker thread.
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
    /// Check before and after the read. The desktop viewer receives
    /// a path and will reopen it independently after handoff.
    pub(crate) fn verified_path(self) -> Result<PathBuf, OpenChartError> {
        let original = self.original.ok_or(OpenChartError::Unverified)?;
        let expected = self.digest.ok_or(OpenChartError::Unverified)?;
        check_identity(&self.path, &original)?;
        let mut file = File::open(&self.path)?.take(original.len());
        let mut writer = PngWriter::new(io::sink());
        io::copy(&mut file, &mut writer)?;
        if writer.digest().ok_or(OpenChartError::Unverified)? != expected {
            return Err(OpenChartError::Changed);
        }
        check_identity(&self.path, &original)?;
        Ok(self.path)
    }
}

fn check_identity(path: &Path, original: &Metadata) -> Result<(), OpenChartError> {
    let current = std::fs::symlink_metadata(path)?;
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
