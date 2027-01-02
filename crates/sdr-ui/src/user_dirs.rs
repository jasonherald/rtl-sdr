//! The user's own folders. All of this crate asks here, so that a test build
//! gets a temporary home instead and no test can open or change the user's
//! files. A test below finds code that asks elsewhere.

#[cfg(not(test))]
mod folders {
    use gtk4::glib;
    use sdr_sat::{TleCache, TleCacheError};
    use std::path::PathBuf;

    pub(crate) use glib::{home_dir as home, user_cache_dir as cache, user_config_dir as config};

    pub(crate) fn pictures() -> Option<PathBuf> {
        glib::user_special_dir(glib::UserDirectory::Pictures)
    }

    /// The login session reads this folder, so it does not go through glib.
    pub(crate) fn autostart_config() -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            PathBuf::from(xdg)
        } else if let Some(home) = std::env::var_os("HOME") {
            PathBuf::from(home).join(".config")
        } else {
            // Pathological: no HOME. Write into CWD as a last resort --
            // the user will see autostart fail to launch and that's a
            // clearer signal than a silent drop.
            PathBuf::from(".").join(".config")
        }
    }

    pub(crate) fn tle_cache() -> Result<TleCache, TleCacheError> {
        TleCache::new()
    }
}

#[cfg(test)]
mod folders {
    use sdr_sat::{TleCache, TleCacheError};
    use sdr_types::test_home;
    use std::path::PathBuf;

    pub(crate) fn home() -> PathBuf {
        test_home::path().to_owned()
    }

    pub(crate) fn config() -> PathBuf {
        home().join(".config")
    }

    pub(crate) fn cache() -> PathBuf {
        home().join(".cache")
    }

    pub(crate) fn pictures() -> Option<PathBuf> {
        test_home::folder("Pictures")
    }

    pub(crate) fn autostart_config() -> PathBuf {
        config()
    }

    pub(crate) fn tle_cache() -> Result<TleCache, TleCacheError> {
        test_home::folder(".cache/sdr-rs/tle")
            .map(TleCache::with_dir)
            .ok_or(TleCacheError::NoCacheDir)
    }
}

pub(crate) use folders::{autostart_config, cache, config, home, pictures, tle_cache};

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    /// What leads to a folder of the user.
    const WAYS: [&str; 8] = [
        "home_dir",
        "user_config_dir",
        "user_cache_dir",
        "user_data_dir",
        "user_state_dir",
        "user_special_dir",
        "dirs_next::",
        "TleCache::new()",
    ];
    /// The variables that the same folders come from.
    const VARIABLES: [&str; 2] = ["\"HOME\"", "\"XDG_"];

    /// Each gives its own tests the temporary home, except `main.rs`, which
    /// has no tests.
    const ALLOWED: [&str; 5] = [
        "src/main.rs",
        "crates/sdr-core/src/user_dirs.rs",
        "crates/sdr-sat/src/user_dirs.rs",
        "crates/sdr-transcription/src/user_dirs.rs",
        "crates/sdr-ui/src/user_dirs.rs",
    ];

    fn rust_files(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(folder).expect("source folder") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                rust_files(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn nothing_else_asks_for_a_folder_of_the_user() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        rust_files(&root.join("crates"), &mut files);
        rust_files(&root.join("src"), &mut files);
        let mut seen = 0;
        for file in files {
            let name = file.strip_prefix(&root).expect("below the root");
            let allowed = ALLOWED.iter().any(|allowed| name == Path::new(allowed));
            let text = fs::read_to_string(&file).expect("source file");
            for (index, line) in text.lines().enumerate() {
                let code = !line.trim_start().starts_with("//");
                let asks = WAYS.iter().chain(&VARIABLES).any(|way| line.contains(way));
                if code && asks {
                    seen += 1;
                    let at = format!("{}:{}", name.display(), index + 1);
                    assert!(allowed, "{at}: ask the crate's `user_dirs` instead");
                }
            }
        }
        assert!(seen > 0, "the search finds the known places");
    }

    #[test]
    fn a_test_gets_no_folder_of_the_user() {
        let home = home();
        assert_eq!(home, sdr_types::test_home::path());
        for folder in [
            Some(config()),
            Some(cache()),
            Some(autostart_config()),
            pictures(),
        ] {
            assert!(folder.is_some_and(|folder| folder.starts_with(&home)));
        }
        assert!(crate::app::config_path().starts_with(&home));
    }
}
