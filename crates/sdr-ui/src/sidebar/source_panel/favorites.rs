//! `rtl_tcp` favorites + last-connected persistence for the Source
//! panel (issue #819): the [`FavoriteEntry`] / [`LastConnectedServer`]
//! records, their config load/save round-trips, and the
//! `last_seen_unix` clock helper. Split out of `source_panel.rs`
//! per the file-size pass.

use std::sync::Arc;

use sdr_config::ConfigManager;

use super::{KEY_RTL_TCP_CLIENT_FAVORITES, KEY_RTL_TCP_CLIENT_LAST_CONNECTED};

/// Snapshot of a previously-connected `rtl_tcp` server. Serialized
/// into the `rtl_tcp_client_last_connected` config entry so the
/// next app launch can repopulate the hostname / port / nickname
/// fields without waiting for mDNS to rediscover.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LastConnectedServer {
    /// Hostname or IP literal the Connect button dialed — either
    /// a resolved address (`192.168.1.5`) or an mDNS hostname
    /// (`shack-pi.local.`), whichever the discovery layer yielded.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// User-facing nickname — normally the mDNS TXT nickname, or
    /// the `instance_name` when no nickname was published.
    pub nickname: String,
}

/// Rich favorite-entry record. Persisted in the
/// `rtl_tcp_client_favorites` config array as a JSON object per
/// entry. Keeps the stable `key` (hostname:port — see
/// `window.rs::favorite_key`) alongside display metadata the
/// favorites slide-out shows even when the server is offline: the
/// nickname the user last saw, the tuner type and gain-step count
/// from the last mDNS announcement, and a "last seen" wall-clock
/// stamp.
///
/// Optional fields default to `None` so a freshly-starred server
/// with no cached metadata still round-trips correctly, and so
/// legacy bare-string entries (PR #335 schema) can be read back
/// without drift — see `load_favorites`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FavoriteEntry {
    /// Stable identity: `format!("{}:{}", hostname, port)`. Same
    /// value produced by `window.rs::favorite_key` on the live
    /// `DiscoveredServer`. Load-bearing — two entries with the
    /// same key refer to the same endpoint.
    pub key: String,
    /// User-facing label. Preferred source: the mDNS TXT
    /// `nickname`. Fallback: the DNS-SD `instance_name`. For a
    /// migrated legacy entry this is the same string as `key`
    /// until the server re-announces and the user re-stars (or
    /// next-session metadata refresh lands).
    pub nickname: String,
    /// Tuner model from the last-seen `DiscoveredServer` TXT
    /// record, e.g. `"R820T"`. `None` for offline-only entries
    /// we haven't seen since the schema upgrade.
    pub tuner_name: Option<String>,
    /// Gain-step count from the same TXT record. `None` same as
    /// `tuner_name`.
    pub gain_count: Option<u32>,
    /// Unix timestamp (seconds) of the most recent
    /// `ServerAnnounced` event for this `key`. `None` when we
    /// haven't seen the server this session.
    pub last_seen_unix: Option<u64>,
    /// Last-used role against this server: `"control"` or
    /// `"listen"`. Stored as a string (via
    /// `serde(rename_all = "snake_case")` on the enum) rather
    /// than the raw enum so the JSON is human-readable and a
    /// future enum-variant rename doesn't silently break
    /// deserialization. `None` until the user explicitly picks
    /// a role for this server; the connect path defaults to
    /// Control when `None`. Per issue #396.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_role: Option<FavoriteRole>,
    /// Whether the most recent mDNS TXT for this server
    /// advertised `auth_required=true`. Pre-populated from
    /// discovery events so the UI can reveal the Server key
    /// field BEFORE the user clicks Connect (saves a round
    /// trip through the `AuthRequired` error path). `None`
    /// means "unknown" — either we've never seen a TXT, or the
    /// record didn't carry the field (older server, non-sdr-rs
    /// server). Per issue #396.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_required: Option<bool>,
}

/// Favorite-entry serialized form of a client's preferred role
/// for a given server. `snake_case` so the JSON surface reads
/// as `"control"` / `"listen"` — easier to hand-edit and
/// more forgiving across future enum changes. Per #396.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FavoriteRole {
    Control,
    Listen,
}

impl FavoriteRole {
    /// Translate to the wire-level `sdr_server_rtltcp::extension::Role`
    /// the client hello will carry. Kept as a separate crate
    /// boundary so `FavoriteEntry` doesn't force a dep on
    /// `sdr-server-rtltcp` at every call site that reads a
    /// serialized favorite.
    pub fn as_wire_role(self) -> sdr_server_rtltcp::extension::Role {
        match self {
            Self::Control => sdr_server_rtltcp::extension::Role::Control,
            Self::Listen => sdr_server_rtltcp::extension::Role::Listen,
        }
    }

    /// Inverse: build a `FavoriteRole` from a wire-level
    /// `Role`. Used when persisting a newly-chosen role back to
    /// the favorite entry after a successful connect.
    pub fn from_wire_role(role: sdr_server_rtltcp::extension::Role) -> Self {
        match role {
            sdr_server_rtltcp::extension::Role::Control => Self::Control,
            sdr_server_rtltcp::extension::Role::Listen => Self::Listen,
        }
    }
}

/// Load the persisted favorites list. Returns an empty `Vec` on
/// first launch / absent / corrupt config — safe to call
/// unconditionally.
///
/// **Backward compatibility:** accepts two on-disk shapes:
///
/// 1. **Current (PR #315):** `Vec<FavoriteEntry>` — array of JSON
///    objects, each decoded via `serde_json::from_value`. Objects
///    that fail to deserialize are skipped AND logged at
///    `tracing::warn!` with the offending entry index and the
///    serde error, so schema drift is diagnosable in bug reports
///    instead of silently eating favorites. They stay in the config
///    until the same server is starred again: see [`save_favorites`].
/// 2. **Legacy (PR #335):** `Vec<String>` — array of bare
///    `hostname:port` keys. Upgraded in-place by constructing a
///    `FavoriteEntry` with `nickname = key` and every optional
///    metadata field set to `None`. Those blanks fill in on the
///    next re-announce + re-star, so no user-visible data is lost
///    — just a one-session degraded display until the server is
///    seen again.
pub fn load_favorites(config: &Arc<ConfigManager>) -> Vec<FavoriteEntry> {
    config.read(|v| {
        let Some(arr) = v
            .get(KEY_RTL_TCP_CLIENT_FAVORITES)
            .and_then(serde_json::Value::as_array)
        else {
            return Vec::new();
        };
        arr.iter()
            .enumerate()
            .filter_map(|(idx, entry)| match parse_favorite(entry) {
                Ok(fav) => Some(fav),
                // Hand-edited JSON or a shape we don't recognize. Skip
                // the entry so the rest of the list still loads, but log
                // so a "my favorite disappeared" bug report surfaces the
                // parse failure.
                Err(err) => {
                    tracing::warn!(
                        entry_index = idx,
                        error = %err,
                        "skipping corrupt rtl_tcp favorite entry",
                    );
                    None
                }
            })
            .collect()
    })
}

/// Decode one stored entry, in either shape [`load_favorites`] accepts.
/// [`save_favorites`] uses the same rule to tell which stored entries
/// were never loaded, so the two cannot disagree.
fn parse_favorite(entry: &serde_json::Value) -> Result<FavoriteEntry, serde_json::Error> {
    let Some(key) = entry.as_str() else {
        return serde_json::from_value(entry.clone());
    };
    // Legacy bare-string entry. Build a stub so the slide-out still has
    // something to render while the user waits for the server to
    // re-announce. Role and auth-required stay `None`, which the connect
    // path treats as "unknown" (role defaults to Control, auth_required
    // is decided by the server on first connect).
    Ok(FavoriteEntry {
        key: key.to_string(),
        nickname: key.to_string(),
        tuner_name: None,
        gain_count: None,
        last_seen_unix: None,
        requested_role: None,
        auth_required: None,
    })
}

/// Persist the favorites list as a JSON array of `FavoriteEntry`
/// objects. Callers pass the current UI state of pinned entries, which
/// replaces every stored entry that [`load_favorites`] can read. Stored
/// entries it cannot read are not in that state, so they are written
/// back unchanged after the given ones (#1117), except one whose `key`
/// a given entry has too: the user starred that server again after the
/// load skipped it, and the newer entry replaces the old one.
pub fn save_favorites(config: &Arc<ConfigManager>, favorites: &[FavoriteEntry]) {
    store_favorites(config, favorites);
}

/// Body of [`save_favorites`], generic so a test can pass an entry that
/// fails to serialize. Such a failure is logged and leaves the stored
/// list as it is.
fn store_favorites<T: serde::Serialize>(config: &ConfigManager, favorites: &[T]) {
    let entries: Result<Vec<_>, _> = favorites.iter().map(serde_json::to_value).collect();
    let mut entries = match entries {
        Ok(entries) => entries,
        Err(err) => {
            tracing::error!(error = %err, "cannot serialize rtl_tcp favorites, keeping the saved list");
            return;
        }
    };
    config.write(|v| {
        let stored = &mut v[KEY_RTL_TCP_CLIENT_FAVORITES];
        if let Some(old) = stored.as_array_mut() {
            old.retain(|entry| parse_favorite(entry).is_err() && !is_superseded(entry, &entries));
            entries.append(old);
        }
        *stored = serde_json::Value::Array(entries);
    });
}

/// Whether one of `saved` is for the same server as the unreadable
/// stored `entry`. An entry without a string `key` is never superseded.
fn is_superseded(entry: &serde_json::Value, saved: &[serde_json::Value]) -> bool {
    let Some(key) = stored_key(entry) else {
        return false;
    };
    let superseded = saved.iter().any(|new| stored_key(new) == Some(key));
    if superseded {
        tracing::info!(key, "replacing an unreadable rtl_tcp favorite entry");
    }
    superseded
}

fn stored_key(entry: &serde_json::Value) -> Option<&str> {
    entry.get("key")?.as_str()
}

/// Current wall-clock time as Unix seconds. Helper for building
/// `FavoriteEntry::last_seen_unix` on star-toggle / re-announce.
/// Saturating-zero on clock skew (pre-epoch system time) so
/// we never return a garbage very-large value from a
/// `Duration::as_secs` on an error path.
pub fn now_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Load the last-connected server snapshot, if any was recorded.
/// Returns `None` on first launch or when the stored blob fails
/// to deserialize (schema drift, hand-edited config, etc.).
pub fn load_last_connected(config: &Arc<ConfigManager>) -> Option<LastConnectedServer> {
    config.read(|v| {
        v.get(KEY_RTL_TCP_CLIENT_LAST_CONNECTED)
            .and_then(|entry| serde_json::from_value(entry.clone()).ok())
    })
}

/// Persist a `LastConnectedServer` snapshot. Called from the
/// discovery-row Connect handler and from any manual-server
/// connect path once that UI exists.
pub fn save_last_connected(config: &Arc<ConfigManager>, server: &LastConnectedServer) {
    config.write(|v| {
        // Serialize via serde_json::to_value so we don't re-embed
        // JSON-encoded text inside a JSON string (the common
        // round-trip mistake here).
        v[KEY_RTL_TCP_CLIENT_LAST_CONNECTED] =
            serde_json::to_value(server).unwrap_or(serde_json::Value::Null);
    });
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const READABLE_KEY: &str = "shack-pi.local.:1234";
    const STARRED_KEY: &str = "attic-pi.local.:1234";
    /// Key of [`newer_build_entry`].
    const UNREADABLE_KEY: &str = "barn-pi.local.:1234";
    /// Enough saves to show that a kept entry is neither lost nor copied.
    const SAVE_ROUNDS: usize = 3;

    fn favorite(key: &str) -> FavoriteEntry {
        FavoriteEntry {
            key: key.into(),
            nickname: key.into(),
            tuner_name: None,
            gain_count: None,
            last_seen_unix: None,
            requested_role: None,
            auth_required: None,
        }
    }

    /// A favorite as a newer build might store it: a role this build does
    /// not know, and a field it has never heard of.
    fn newer_build_entry() -> Value {
        json!({
            "key": UNREADABLE_KEY,
            "nickname": "Barn Pi",
            "requested_role": "observer",
            "future": { "nested": [1, null, "x"] },
        })
    }

    fn config_with(entries: &Value) -> Arc<ConfigManager> {
        Arc::new(ConfigManager::in_memory(
            &json!({ KEY_RTL_TCP_CLIENT_FAVORITES: entries }),
        ))
    }

    fn stored(config: &ConfigManager) -> Vec<Value> {
        config.read(|v| {
            v[KEY_RTL_TCP_CLIENT_FAVORITES]
                .as_array()
                .expect("the stored favorites are an array")
                .clone()
        })
    }

    fn keys(favorites: &[FavoriteEntry]) -> Vec<&str> {
        favorites.iter().map(|f| f.key.as_str()).collect()
    }

    #[test]
    fn unreadable_favorite_survives_a_save() {
        let config = config_with(&json!([newer_build_entry(), favorite(READABLE_KEY)]));
        let mut favorites = load_favorites(&config);
        favorites.push(favorite(STARRED_KEY));
        save_favorites(&config, &favorites);

        assert_eq!(
            stored(&config),
            [
                json!(favorite(READABLE_KEY)),
                json!(favorite(STARRED_KEY)),
                newer_build_entry(),
            ]
        );
    }

    #[test]
    fn unreadable_favorites_survive_edits_of_the_others_across_restarts() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        let unreadable = [newer_build_entry(), json!(null), json!({ "key": 7 })];
        let mut entries = unreadable.to_vec();
        entries.insert(1, json!(favorite(READABLE_KEY)));
        std::fs::write(
            &path,
            json!({ KEY_RTL_TCP_CLIENT_FAVORITES: entries }).to_string(),
        )
        .expect("write the config");
        let open = || Arc::new(ConfigManager::load(&path, &json!({})).expect("load the config"));

        for round in 0..SAVE_ROUNDS {
            let config = open();
            let mut favorites = load_favorites(&config);
            favorites[0].nickname = format!("Renamed {round}");
            favorites.insert(0, favorite(&format!("new-{round}.local.:1234")));
            save_favorites(&config, &favorites);
            config.save().expect("save the config");
            let after = stored(&open());
            assert_eq!(after.len(), favorites.len() + unreadable.len());
            assert_eq!(after[favorites.len()..], unreadable, "round {round}");
        }

        let config = open();
        save_favorites(&config, &[]);
        assert_eq!(stored(&config), unreadable, "every readable one unstarred");
    }

    /// Entries that no starred server can supersede: one for another
    /// server, one without a key, one with a key that is not a string,
    /// and one that is not an object.
    fn unreadable_for_no_starred_server() -> [Value; 4] {
        [
            json!({ "key": "loft-pi.local.:1234", "nickname": 7 }),
            json!({ "nickname": UNREADABLE_KEY }),
            json!({ "key": 7, "nickname": UNREADABLE_KEY }),
            json!([UNREADABLE_KEY]),
        ]
    }

    #[test]
    fn starring_a_server_again_replaces_its_unreadable_entry() {
        let kept = unreadable_for_no_starred_server();
        let mut entries = kept.to_vec();
        entries.insert(1, newer_build_entry());
        let config = config_with(&json!(entries));
        let mut favorites = load_favorites(&config);
        assert!(favorites.is_empty());

        favorites.push(favorite(UNREADABLE_KEY));
        save_favorites(&config, &favorites);
        let after = stored(&config);
        assert_eq!(after[0], json!(favorite(UNREADABLE_KEY)));
        assert_eq!(after[1..], kept);
    }

    #[test]
    fn unstarring_a_server_that_was_starred_again_leaves_no_entry_for_it() {
        let kept = unreadable_for_no_starred_server();
        let mut entries = kept.to_vec();
        entries.push(newer_build_entry());
        let config = config_with(&json!(entries));
        save_favorites(&config, &[favorite(UNREADABLE_KEY)]);
        save_favorites(&config, &[]);
        assert_eq!(stored(&config), kept);
    }

    #[test]
    fn unreadable_favorite_survives_when_no_saved_key_is_exactly_its_own() {
        let config = config_with(&json!([newer_build_entry()]));
        // The same host on a longer port, and the same nickname.
        let mut other_port = favorite("barn-pi.local.:12345");
        other_port.nickname = "Barn Pi".into();
        let saved = [other_port, favorite("BARN-PI.local.:1234")];
        save_favorites(&config, &saved);
        assert_eq!(stored(&config)[saved.len()..], [newer_build_entry()]);

        save_favorites(&config, &[]);
        assert_eq!(stored(&config), [newer_build_entry()]);
    }

    #[test]
    fn unstarred_and_legacy_favorites_are_not_kept_as_unreadable() {
        let config = config_with(&json!([READABLE_KEY, favorite(STARRED_KEY)]));
        let mut favorites = load_favorites(&config);
        assert_eq!(keys(&favorites), [READABLE_KEY, STARRED_KEY]);
        favorites.pop();
        save_favorites(&config, &favorites);
        assert_eq!(stored(&config), [json!(favorite(READABLE_KEY))]);
    }

    #[test]
    fn serialization_failure_leaves_the_stored_favorites_unchanged() {
        struct Unserializable;
        impl serde::Serialize for Unserializable {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("injected"))
            }
        }

        let entries = json!([newer_build_entry(), favorite(READABLE_KEY)]);
        let config = config_with(&entries);
        store_favorites(&config, &[Unserializable]);
        assert_eq!(
            config.read(|v| v[KEY_RTL_TCP_CLIENT_FAVORITES].clone()),
            entries
        );
    }
}
