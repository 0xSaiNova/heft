use std::fs;
use std::path::Path;

use heft::audit::categories::AuditCategory;
use heft::audit::{self, AuditConfig, AuditResult};

fn audit_dir(root: &Path) -> AuditResult {
    audit::run(&AuditConfig {
        roots: vec![root.to_path_buf()],
        ..AuditConfig::default()
    })
}

#[test]
fn files_inside_artifact_dirs_count_as_dev_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let deps = tmp.path().join("target").join("debug").join("deps");
    let package = tmp.path().join("node_modules").join("pkg");
    fs::create_dir_all(&deps).unwrap();
    fs::create_dir_all(&package).unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "[package]").unwrap();
    fs::write(deps.join("app.rlib"), [0; 100]).unwrap();
    fs::write(package.join("README.md"), [0; 50]).unwrap();

    let result = audit_dir(tmp.path());

    assert_eq!(
        result.by_category.get(&AuditCategory::DevArtifacts),
        Some(&150)
    );
}

#[test]
fn hidden_directories_are_counted() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join(".npm");
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("blob"), [0; 100]).unwrap();

    let result = audit_dir(tmp.path());

    assert_eq!(result.file_count, 1);
    assert_eq!(result.total_bytes, 100);
}
