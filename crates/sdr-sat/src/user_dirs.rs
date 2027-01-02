//! The user's cache folder, or a temporary one in a test build of this crate.

#[cfg(not(test))]
pub(crate) use dirs_next::cache_dir as cache;

#[cfg(test)]
pub(crate) fn cache() -> Option<std::path::PathBuf> {
    sdr_types::test_home::folder(".cache")
}
