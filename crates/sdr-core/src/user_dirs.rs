//! The user's home folder, or a temporary one in a test build of this crate.

use std::path::PathBuf;

#[cfg(not(test))]
pub(crate) fn home() -> PathBuf {
    dirs_next::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
pub(crate) fn home() -> PathBuf {
    sdr_types::test_home::path().to_owned()
}
