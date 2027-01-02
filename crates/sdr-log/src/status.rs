//! Why there is no log file at the moment, for the user.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use crate::LogError;

/// Why no log is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Another copy of the app writes it.
    OtherCopy,
    DiskFull,
    /// The files or their folder cannot be written by this user.
    NotAllowed,
    /// A link, a folder or the like has the place of a file, or the reverse.
    InTheWay,
    /// The thread that writes is gone, and with it the log of this run.
    Ended,
    Other,
}

impl From<&LogError> for Trouble {
    fn from(error: &LogError) -> Self {
        let source = match error {
            LogError::Busy => return Self::OtherCopy,
            LogError::InTheWay { .. } => return Self::InTheWay,
            LogError::Io { source, .. } => source,
        };
        match source.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::DiskFull,
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Self::NotAllowed,
            io::ErrorKind::AlreadyExists
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::NotADirectory => Self::InTheWay,
            _ => Self::Other,
        }
    }
}

/// What the writer last said about itself.
#[derive(Clone, Debug, Default)]
pub(crate) struct Status(Arc<Mutex<Option<Trouble>>>);

impl Status {
    pub(crate) fn set(&self, trouble: Option<Trouble>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = trouble;
    }

    pub(crate) fn get(&self) -> Option<Trouble> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
