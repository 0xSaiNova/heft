use std::fs;
use std::path::PathBuf;

use heft::clean::{self, CleanMode, CleanOptions};
use heft::safety::{SafetyInfo, SafetyTier};
use heft::scan::detector::{BloatCategory, BloatEntry, Location};
use heft::scan::ScanResult;

fn entry_at(path: PathBuf, active: Option<bool>, staleness: Option<f64>) -> BloatEntry {
    BloatEntry {
        category: BloatCategory::ProjectArtifacts,
        name: path.file_name().unwrap().to_string_lossy().to_string(),
        location: Location::FilesystemPath(path),
        size_bytes: 1000,
        reclaimable_bytes: 1000,
        last_modified: None,
        cleanup_hint: None,
        active,
        active_reason: if active == Some(true) {
            Some("test".to_string())
        } else {
            None
        },
        staleness_score: staleness,
        safety: None,
    }
}

fn scan_result(entries: Vec<BloatEntry>) -> ScanResult {
    ScanResult {
        entries,
        diagnostics: vec![],
        duration_ms: None,
        detector_timings: vec![],
        peak_memory_bytes: None,
        detector_memory: vec![],
    }
}

fn default_opts() -> CleanOptions {
    CleanOptions {
        category_filter: None,
        include_active: false,
        stale_only: false,
        safe_only: false,
        include_volumes: false,
    }
}

#[test]
fn dry_run_does_not_delete() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let target = tmp.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("file"), "data").unwrap();

    let result = scan_result(vec![entry_at(target.clone(), Some(false), Some(5.0))]);
    let cr = clean::run(&result, CleanMode::DryRun, default_opts());

    assert!(target.exists(), "dry-run must not delete directories");
    assert!(
        !cr.deleted.is_empty(),
        "dry-run should report what it would delete"
    );
}

#[test]
fn execute_mode_deletes() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let target = tmp.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("file"), "data").unwrap();
    assert!(target.exists());

    let result = scan_result(vec![entry_at(target.clone(), Some(false), Some(5.0))]);
    let cr = clean::run(&result, CleanMode::Execute, default_opts());

    assert!(!target.exists(), "execute mode should delete the directory");
    assert_eq!(cr.bytes_freed, 1000);
}

#[test]
fn active_entries_skipped_when_not_included() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let active_dir = tmp.path().join("active");
    let stale_dir = tmp.path().join("stale");
    fs::create_dir(&active_dir).unwrap();
    fs::create_dir(&stale_dir).unwrap();

    let entries = vec![
        entry_at(active_dir.clone(), Some(true), Some(0.0)),
        entry_at(stale_dir.clone(), Some(false), Some(5.0)),
    ];
    let result = scan_result(entries);
    let opts = CleanOptions {
        include_active: false,
        ..default_opts()
    };
    let _cr = clean::run(&result, CleanMode::Execute, opts);

    assert!(active_dir.exists(), "active entry must be protected");
    assert!(!stale_dir.exists(), "stale entry should be deleted");
}

#[test]
fn active_entries_deleted_when_included() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let active_dir = tmp.path().join("active");
    fs::create_dir(&active_dir).unwrap();

    let result = scan_result(vec![entry_at(active_dir.clone(), Some(true), Some(0.0))]);
    let opts = CleanOptions {
        include_active: true,
        ..default_opts()
    };
    let _cr = clean::run(&result, CleanMode::Execute, opts);

    assert!(!active_dir.exists(), "include_active should allow deletion");
}

#[test]
fn stale_only_filters_fresh_entries() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let fresh_dir = tmp.path().join("fresh");
    let stale_dir = tmp.path().join("stale");
    let unknown_dir = tmp.path().join("unknown");
    fs::create_dir(&fresh_dir).unwrap();
    fs::create_dir(&stale_dir).unwrap();
    fs::create_dir(&unknown_dir).unwrap();

    let entries = vec![
        entry_at(fresh_dir.clone(), Some(false), Some(0.0)),
        entry_at(stale_dir.clone(), Some(false), Some(5.0)),
        entry_at(unknown_dir.clone(), Some(false), None),
    ];
    let result = scan_result(entries);
    let opts = CleanOptions {
        stale_only: true,
        ..default_opts()
    };
    let _cr = clean::run(&result, CleanMode::Execute, opts);

    assert!(fresh_dir.exists(), "fresh entry (score 0) must be skipped");
    assert!(
        !stale_dir.exists(),
        "stale entry (score 5) should be deleted"
    );
    assert!(
        unknown_dir.exists(),
        "unknown entry (no score) must be skipped"
    );
}

#[test]
fn category_filter_works() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let cache_dir = tmp.path().join("cache");
    let artifact_dir = tmp.path().join("artifact");
    fs::create_dir(&cache_dir).unwrap();
    fs::create_dir(&artifact_dir).unwrap();

    let mut cache_entry = entry_at(cache_dir.clone(), Some(false), Some(5.0));
    cache_entry.category = BloatCategory::PackageCache;
    let artifact_entry = entry_at(artifact_dir.clone(), Some(false), Some(5.0));

    let result = scan_result(vec![cache_entry, artifact_entry]);
    let opts = CleanOptions {
        category_filter: Some(vec![BloatCategory::PackageCache]),
        ..default_opts()
    };
    let _cr = clean::run(&result, CleanMode::Execute, opts);

    assert!(!cache_dir.exists(), "cache category should be cleaned");
    assert!(
        artifact_dir.exists(),
        "artifact category should be skipped by filter"
    );
}

#[test]
fn missing_path_does_not_panic() {
    let entry = entry_at(
        PathBuf::from("/tmp/heft-nonexistent-path-12345"),
        Some(false),
        Some(5.0),
    );
    let result = scan_result(vec![entry]);
    let cr = clean::run(&result, CleanMode::Execute, default_opts());

    assert!(
        !cr.errors.is_empty(),
        "should report error for missing path"
    );
}

#[test]
fn refuses_to_delete_outside_home() {
    // the clean engine validates paths are under $HOME or /tmp
    // /usr/share is neither, so it should be refused
    let entry = entry_at(
        PathBuf::from("/usr/share/fake-heft-test"),
        Some(false),
        Some(5.0),
    );
    let result = scan_result(vec![entry]);
    let cr = clean::run(&result, CleanMode::Execute, default_opts());

    assert!(
        cr.errors.iter().any(|e| e.contains("refusing")),
        "should refuse to delete path outside home: {:?}",
        cr.errors
    );
}

#[test]
fn safe_only_keeps_caution_and_unclassified_entries() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let entry_with_tier = |name: &str, tier: Option<SafetyTier>| {
        let dir = tmp.path().join(name);
        fs::create_dir(&dir).unwrap();
        let mut entry = entry_at(dir, Some(false), Some(5.0));
        entry.safety = tier.map(|tier| SafetyInfo {
            tier,
            reason: "test".to_string(),
            git_dirty_files: None,
        });
        entry
    };
    let result = scan_result(vec![
        entry_with_tier("disposable", Some(SafetyTier::Disposable)),
        entry_with_tier("rebuildable", Some(SafetyTier::Rebuildable)),
        entry_with_tier("caution", Some(SafetyTier::Caution)),
        entry_with_tier("unclassified", None),
    ]);
    let opts = CleanOptions {
        safe_only: true,
        ..default_opts()
    };
    clean::run(&result, CleanMode::Execute, opts);

    assert!(!tmp.path().join("disposable").exists());
    assert!(!tmp.path().join("rebuildable").exists());
    assert!(tmp.path().join("caution").exists());
    assert!(tmp.path().join("unclassified").exists());
}

#[test]
fn docker_volumes_need_explicit_opt_in() {
    let mut volumes = entry_at(PathBuf::from("/tmp/unused"), Some(false), Some(5.0));
    volumes.category = BloatCategory::ContainerData;
    volumes.location = Location::Aggregate("Local Volumes".to_string());
    let result = scan_result(vec![volumes]);

    let skipped = clean::run(&result, CleanMode::DryRun, default_opts());
    assert!(skipped.deleted.is_empty());
    assert_eq!(skipped.bytes_freed, 0);

    let opts = CleanOptions {
        safe_only: true,
        include_volumes: true,
        ..default_opts()
    };
    let included = clean::run(&result, CleanMode::DryRun, opts);
    assert_eq!(included.deleted.len(), 1);
}

#[test]
fn refuses_to_delete_through_parent_components() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-clean")
        .tempdir()
        .unwrap();
    let inside = tmp.path().join("inside");
    let outside = tmp.path().join("outside");
    fs::create_dir(&inside).unwrap();
    fs::create_dir(&outside).unwrap();

    let sneaky = inside.join("..").join("outside");
    let result = scan_result(vec![entry_at(sneaky, Some(false), Some(5.0))]);
    let cr = clean::run(&result, CleanMode::Execute, default_opts());

    assert!(outside.exists());
    assert!(cr.errors.iter().any(|e| e.contains("refusing")));
}
