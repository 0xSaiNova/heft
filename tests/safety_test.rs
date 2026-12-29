use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use heft::safety::{self, SafetyInfo, SafetyTier};
use heft::scan::detector::{BloatCategory, BloatEntry, Location};

/// run a git command in a directory, with user config set so it works on CI
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn entry_with_category(category: BloatCategory, path: &str) -> BloatEntry {
    BloatEntry {
        category,
        name: "test".to_string(),
        location: Location::FilesystemPath(PathBuf::from(path)),
        size_bytes: 1000,
        reclaimable_bytes: 1000,
        last_modified: None,
        cleanup_hint: None,
        active: None,
        active_reason: None,
        staleness_score: Some(5.0),
        safety: None,
    }
}

#[test]
fn categories_map_to_expected_tiers() {
    for (category, tier) in [
        (BloatCategory::PackageCache, SafetyTier::Disposable),
        (BloatCategory::SystemCache, SafetyTier::Disposable),
        (BloatCategory::ContainerData, SafetyTier::Caution),
        (BloatCategory::IdeData, SafetyTier::Caution),
        (BloatCategory::Other, SafetyTier::Caution),
        (BloatCategory::LargeFile, SafetyTier::UserData),
    ] {
        let entry = entry_with_category(category, "/tmp/test");
        assert_eq!(safety::classify_safety(&entry).tier, tier, "{category:?}");
    }
}

#[test]
fn project_tier_follows_git_state() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let target = root.join("target").display().to_string();
    let classify = || {
        let mut entries = [entry_with_category(
            BloatCategory::ProjectArtifacts,
            &target,
        )];
        safety::classify_all(&mut entries);
        let info = entries[0].safety.clone().unwrap();
        (info.tier, info.git_dirty_files)
    };
    assert_eq!(classify(), (SafetyTier::Caution, None));

    git(root, &["init"]);
    fs::write(root.join("main.rs"), "fn main() {}").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);
    assert_eq!(classify(), (SafetyTier::Rebuildable, Some(0)));

    fs::write(root.join("uncommitted.txt"), "dirty").unwrap();
    assert_eq!(classify(), (SafetyTier::Caution, Some(1)));
}

#[test]
fn should_preselect_respects_tiers() {
    use SafetyTier::{Caution, Disposable, Rebuildable, UserData};
    for (tier, staleness, active, include_active, expected) in [
        (Some(Disposable), 5.0, false, false, true),
        (Some(Rebuildable), 5.0, false, false, true),
        (Some(Caution), 5.0, false, false, false),
        (Some(UserData), 5.0, false, false, false),
        (None, 5.0, false, false, false),
        (Some(Disposable), 0.0, false, false, false),
        (Some(Disposable), 5.0, true, false, false),
        (Some(Disposable), 5.0, true, true, true),
    ] {
        let mut entry = entry_with_category(BloatCategory::PackageCache, "/tmp/test");
        entry.staleness_score = Some(staleness);
        entry.active = Some(active);
        entry.safety = tier.map(|tier| SafetyInfo {
            tier,
            reason: String::new(),
            git_dirty_files: None,
        });
        assert_eq!(safety::should_preselect(&entry, include_active), expected);
    }
}
