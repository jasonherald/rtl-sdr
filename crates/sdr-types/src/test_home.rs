//! For tests: a home folder that is not the user's.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// The home folder of this test binary, the same one at every call. It does
/// not exist until a test writes into it, so most runs leave nothing behind.
/// It is in the build folder of the workspace: nobody else can put files
/// there first, as they could in the temporary folder that all users share.
#[must_use]
pub fn path() -> &'static Path {
    static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
        let started = SystemTime::now().duration_since(UNIX_EPOCH);
        // The time keeps a later process with the same id out of old files.
        let name = format!(
            "sdr-rs-test-home-{}-{}",
            std::process::id(),
            started.unwrap_or_default().as_nanos()
        );
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-homes")
            .join(name)
    });
    &HOME
}

/// A folder below [`path`], as an `Option` like the lookups it stands in for.
#[must_use]
pub fn folder(name: &str) -> Option<PathBuf> {
    Some(path().join(name))
}
