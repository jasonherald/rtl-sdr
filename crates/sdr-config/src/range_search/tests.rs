use super::*;
use sdr_types::range::{Direction, RangeSettings};
use serde_json::json;
use std::fs;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const LOW: u64 = 150_000_000;
const HIGH: u64 = 150_025_000;

fn grid() -> FrequencyGrid {
    RangeSettings::new(LOW, HIGH).grid().expect("test grid")
}

#[test]
fn legacy_and_cluster_configs_only_gain_one_opt_in_section() -> TestResult {
    for cluster in [None, Some(false), Some(true)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.json");
        let mut legacy = json!({
            "bookmarks": [{"frequency": LOW, "priority": 1, "scan": true}],
            "radio": {"gain": 17, "bias_t": false, "center_hz": HIGH},
        });
        if let Some(enabled) = cluster {
            legacy["scanner_cluster"] = enabled.into();
            legacy["scanner_cluster_priority_interruption"] = true.into();
        }
        fs::write(&path, serde_json::to_vec(&legacy)?)?;
        let config = ConfigManager::load(&path, &json!({}))?;
        let mut prefs = config.range_search()?;
        assert_eq!(prefs.grid(), None);
        assert!(!prefs.unsaved());
        assert!(!prefs.clear_current_lockouts());
        assert!(matches!(prefs.lock_out(LOW), Err(PreferencesError::NoGrid)));
        prefs.save(&config)?;
        config.read(|v| assert_eq!(v, &legacy));
        prefs.select(grid());
        prefs.lock_out(HIGH)?;
        prefs.save(&config)?;
        assert!(!prefs.unsaved());
        let mut after: Value = serde_json::from_slice(&fs::read(path)?)?;
        let section = after
            .as_object_mut()
            .expect("object")
            .remove(KEY)
            .expect("saved section");
        assert_eq!(after, legacy);
        assert_eq!(section["mode"], "nfm");
        assert_eq!(section["version"], 1);
        assert_eq!(section.as_object().expect("section").len(), 4);
        assert_eq!(
            section["settings"],
            json!({
                "lower_hz": LOW, "upper_hz": HIGH, "spacing_hz": 12_500,
                "bandwidth_hz": 12_500, "direction": "up",
                "dwell_ms": 100, "hang_ms": 2000
            })
        );
    }
    Ok(())
}

#[test]
fn grid_identity_ignores_receiver_direction_timing_and_filter() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    prefs.select(grid());
    assert!(prefs.lock_out(LOW)?);
    assert!(!prefs.lock_out(LOW)?);
    assert!(prefs.lock_out(HIGH)?);
    prefs.save(&config)?;
    for changed in [
        RangeSettings::new(LOW, HIGH + 1),
        RangeSettings::new(LOW - 12_500, HIGH),
        RangeSettings {
            spacing_hz: 25_000,
            ..grid().settings()
        },
    ] {
        prefs.select(changed.grid()?);
        assert!(prefs.lockouts().is_empty());
    }
    let down = RangeSettings {
        direction: Direction::Down,
        bandwidth_hz: 10_000,
        dwell_ms: 150,
        hang_ms: 750,
        ..grid().settings()
    }
    .grid()?;
    prefs.select(down);
    config.write(|v| v["receiver"] = json!({"source":"airspy", "converter_hz": 120_000_000}));
    prefs.save(&config)?;
    let config = ConfigManager::load(&path, &json!({}))?;
    let prefs = config.range_search()?;
    assert_eq!(prefs.grid(), Some(down));
    assert_eq!(*prefs.lockouts(), BTreeSet::from([LOW, HIGH]));
    config.read(|root| assert_eq!(root["receiver"]["converter_hz"], 120_000_000));
    Ok(())
}

#[test]
fn unlock_and_clear_only_change_the_selected_grid_after_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    let other = RangeSettings {
        spacing_hz: 6250,
        bandwidth_hz: 5000,
        ..grid().settings()
    }
    .grid()?;
    prefs.select(other);
    prefs.lock_out(LOW + 6250)?;
    prefs.select(grid());
    assert!(prefs.lockouts().is_empty());
    prefs.lock_out(LOW)?;
    prefs.lock_out(HIGH)?;
    prefs.save(&config)?;
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    assert!(!prefs.unlock(LOW + 12_500)?);
    assert!(prefs.unlock(LOW)?);
    assert_eq!(*prefs.lockouts(), BTreeSet::from([HIGH]));
    assert!(prefs.clear_current_lockouts());
    assert!(!prefs.clear_current_lockouts());
    prefs.select(other);
    assert_eq!(*prefs.lockouts(), BTreeSet::from([LOW + 6250]));
    prefs.save(&config)?;
    let mut reloaded = ConfigManager::load(&path, &json!({}))?.range_search()?;
    reloaded.select(grid());
    assert!(reloaded.lockouts().is_empty());
    Ok(())
}

#[test]
fn last_point_can_be_recovered_after_restart_at_full_integer_precision() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    prefs.select(RangeSettings::new(u64::MAX, u64::MAX).grid()?);
    prefs.lock_out(u64::MAX)?;
    prefs.save(&config)?;
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    assert_eq!(prefs.lockouts().len(), 1);
    assert!(matches!(
        prefs.lock_out(LOW),
        Err(PreferencesError::OffGrid(LOW))
    ));
    assert!(matches!(
        prefs.unlock(u64::MAX - 1),
        Err(PreferencesError::OffGrid(_))
    ));
    assert!(!prefs.unsaved());
    assert!(prefs.unlock(u64::MAX)?);
    prefs.save(&config)?;
    assert!(
        ConfigManager::load(&path, &json!({}))?
            .range_search()?
            .lockouts()
            .is_empty()
    );
    Ok(())
}

fn section() -> Value {
    let mut prefs = ConfigManager::in_memory(&json!({}))
        .range_search()
        .expect("empty");
    prefs.select(grid());
    prefs.lock_out(LOW).expect("on grid");
    storage::encode(&prefs).expect("valid")
}

#[test]
fn duplicate_groups_merge_without_losing_distinct_frequencies() -> TestResult {
    let mut data = section();
    let mut more = data["lockouts"][0].clone();
    more["channels_hz"] = json!([HIGH, HIGH]);
    data["lockouts"].as_array_mut().expect("groups").push(more);
    let prefs = storage::decode(&data)?;
    assert_eq!(*prefs.lockouts(), BTreeSet::from([LOW, HIGH]));
    let next = storage::encode(&prefs)?;
    assert_eq!(next["lockouts"][0]["channels_hz"], json!([LOW, HIGH]));
    assert_eq!(next["lockouts"].as_array().expect("groups").len(), 1);
    Ok(())
}

#[test]
fn malformed_or_future_data_is_never_partly_applied_or_silently_repaired() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    for (pointer, invalid) in [
        ("", json!(null)),
        ("/version", json!(2)),
        ("/mode", json!("am")),
        ("/settings/direction", json!("left")),
        ("/settings/spacing_hz", json!(0)),
        ("/settings/dwell_ms", json!(0)),
        ("/settings/upper_hz", json!(0)),
        ("/settings/lower_hz", json!(150_000_000.5)),
        ("/lockouts", json!({})),
        ("/lockouts/0/grid/mode", json!("wfm")),
        ("/lockouts/0/grid/spacing_hz", json!(999)),
        ("/lockouts/0", json!([{}, [LOW]])),
        ("/lockouts/0/channels_hz", json!([LOW, LOW + 1])),
        (
            "/lockouts/0/channels_hz",
            json!(vec![LOW; MAX_LOCKOUTS + 1]),
        ),
        (
            "/lockouts",
            json!(vec![section()["lockouts"][0].clone(); MAX_LOCKED_GRIDS + 1]),
        ),
    ] {
        let mut data = section();
        *data.pointer_mut(pointer).expect("test field") = invalid;
        let root = json!({KEY: data, "scanner_cluster": true});
        fs::write(&path, serde_json::to_vec(&root)?)?;
        let config = ConfigManager::load(&path, &json!({}))?;
        assert!(config.range_search().is_err(), "{pointer}");
        config.write(|v| v["other"] = true.into());
        config.flush()?;
        let saved: Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(saved[KEY], data);
        assert_eq!(saved["scanner_cluster"], true);
    }
    let mut data = section();
    data["running"] = true.into();
    assert!(storage::decode(&data).is_err());
    Ok(())
}

#[test]
fn failed_atomic_save_keeps_the_lockout_active_and_retryable() -> TestResult {
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("settings");
    let moved = dir.path().join("offline");
    let path = folder.join("config.json");
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    prefs.select(grid());
    prefs.lock_out(LOW)?;
    prefs.save(&config)?;
    fs::rename(&folder, &moved)?;
    prefs.lock_out(HIGH)?;
    let failure = prefs.save(&config).expect_err("parent unavailable");
    assert!(matches!(failure, PreferencesError::Save(_)));
    assert!(prefs.unsaved());
    assert_eq!(*prefs.lockouts(), BTreeSet::from([LOW, HIGH]));
    fs::rename(&moved, &folder)?;
    let read_disk = || ConfigManager::load(&path, &json!({}))?.range_search();
    assert_eq!(*read_disk()?.lockouts(), BTreeSet::from([LOW]));
    prefs.save(&config)?;
    assert!(!prefs.unsaved());
    assert_eq!(read_disk()?.lockouts(), prefs.lockouts());
    Ok(())
}

#[test]
fn in_memory_fallback_never_reports_a_successful_save() -> TestResult {
    let config = ConfigManager::in_memory(&json!({}));
    let mut prefs = config.range_search()?;
    prefs.select(grid());
    prefs.lock_out(LOW)?;
    assert!(matches!(
        prefs.save(&config),
        Err(PreferencesError::InMemory)
    ));
    assert!(prefs.unsaved());
    assert!(prefs.lockouts().contains(&LOW));
    Ok(())
}

#[test]
fn stale_panel_cannot_replace_a_newer_exclusion() -> TestResult {
    let dir = tempfile::tempdir()?;
    let config = ConfigManager::load(&dir.path().join("config.json"), &json!({}))?;
    let mut first = config.range_search()?;
    let mut second = config.range_search()?;
    first.select(grid());
    second.select(grid());
    first.lock_out(LOW)?;
    first.save(&config)?;
    second.lock_out(HIGH)?;
    assert!(matches!(
        second.save(&config),
        Err(PreferencesError::Conflict)
    ));
    assert!(second.unsaved());
    assert!(second.lockouts().contains(&HIGH));
    assert_eq!(config.range_search()?.lockouts(), first.lockouts());
    Ok(())
}

#[test]
fn full_store_requires_deliberate_removal_and_never_evicts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    let config = ConfigManager::load(&path, &json!({}))?;
    let mut prefs = config.range_search()?;
    let full = RangeSettings::new(LOW, 250_000_000).grid()?;
    prefs.select(full);
    for hz in full.centers().take(MAX_LOCKOUTS) {
        prefs.lock_out(hz)?;
    }
    prefs.save(&config)?;
    let before = fs::read(&path)?;
    assert!(!prefs.lock_out(LOW)?);
    assert!(!prefs.unsaved());
    let extra = full.centers().nth(MAX_LOCKOUTS).expect("extra point");
    prefs.lock_out(extra)?;
    assert!(matches!(prefs.save(&config), Err(PreferencesError::Limit)));
    assert!(prefs.unsaved());
    assert!(prefs.lockouts().contains(&extra));
    assert!(prefs.lockouts().contains(&LOW));
    assert_eq!(fs::read(&path)?, before);
    prefs.unlock(LOW)?;
    prefs.save(&config)?;
    assert_eq!(
        ConfigManager::load(&path, &json!({}))?
            .range_search()?
            .lockouts(),
        prefs.lockouts()
    );
    Ok(())
}

#[test]
fn clearing_a_range_frees_a_grid_slot() -> TestResult {
    let dir = tempfile::tempdir()?;
    let config = ConfigManager::load(&dir.path().join("config.json"), &json!({}))?;
    let mut prefs = config.range_search()?;
    for i in 0..=u64::try_from(MAX_LOCKED_GRIDS)? {
        prefs.select(RangeSettings::new(LOW, HIGH + i).grid()?);
        prefs.lock_out(LOW)?;
    }
    assert!(matches!(prefs.save(&config), Err(PreferencesError::Limit)));
    assert!(prefs.clear_current_lockouts());
    prefs.save(&config)?;
    let mut restored = config.range_search()?;
    assert!(restored.lockouts().is_empty());
    restored.select(grid());
    assert!(restored.lockouts().contains(&LOW));
    Ok(())
}

#[test]
fn background_flush_cannot_acknowledge_a_later_exclusion() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config.json");
    let config = Arc::new(ConfigManager::load(&path, &json!({}))?);
    let mut prefs = config.range_search()?;
    prefs.select(grid());
    let first = prefs.prepare_save(Arc::clone(&config))?;
    prefs.lock_out(LOW)?;
    first()?;
    assert!(prefs.unsaved());
    assert!(
        ConfigManager::load(&path, &json!({}))?
            .range_search()?
            .lockouts()
            .is_empty()
    );
    prefs.prepare_save(Arc::clone(&config))?()?;
    assert!(!prefs.unsaved());
    assert!(
        ConfigManager::load(&path, &json!({}))?
            .range_search()?
            .lockouts()
            .contains(&LOW)
    );
    Ok(())
}
