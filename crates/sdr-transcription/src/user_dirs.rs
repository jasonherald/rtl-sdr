//! The user's data folder, or a temporary one in a test build of this crate.

use std::path::PathBuf;

#[cfg(not(test))]
pub(crate) fn data() -> PathBuf {
    dirs_next::data_dir().unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
pub(crate) fn data() -> PathBuf {
    sdr_types::test_home::path().join(".local/share")
}
