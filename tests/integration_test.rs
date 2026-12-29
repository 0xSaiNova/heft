use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use heft::config::Config;
use heft::platform::Platform;
use heft::scan;
use heft::scan::detector::BloatCategory;

// helper to filter results by category
fn project_entries(result: &scan::ScanResult) -> Vec<&scan::detector::BloatEntry> {
    result
        .entries
        .iter()
        .filter(|e| e.category == BloatCategory::ProjectArtifacts)
        .collect()
}

#[allow(dead_code)]
fn tmpdir() -> tempfile::TempDir {
    // TempDir::new() uses ".tmp" prefix which is filtered by is_hidden().
    // use a non-hidden prefix so the project scanner can traverse into it.
    tempfile::Builder::new()
        .prefix("heft-test")
        .tempdir()
        .unwrap()
}

fn test_config(root: PathBuf) -> Config {
    Config {
        roots: vec![root],
        timeout: Duration::from_secs(30),
        disabled_detectors: std::collections::HashSet::from(["docker".to_string()]),
        json_output: false,
        verbose: false,
        progressive: false,
        platform: Platform::Linux,
        activity: heft::activity::ActivityConfig::default(),
        staleness: None,
    }
}

// ============================================================================
// Project detector tests
// ============================================================================

#[test]
fn empty_and_missing_roots_return_no_project_entries() {
    let temp = tmpdir();
    let mut config = test_config(temp.path().to_path_buf());
    config.roots.push(temp.path().join("missing"));

    let result = scan::run(&config);
    assert!(project_entries(&result).is_empty());
    assert!(result
        .diagnostics
        .iter()
        .any(|d| d.contains("does not exist")));
}

#[test]
fn recent_work_marks_project_active() {
    let temp = tmpdir();
    let project = temp.path().join("app");
    let logs = project.join(".git").join("logs");
    fs::create_dir_all(project.join("node_modules")).unwrap();
    fs::create_dir_all(&logs).unwrap();
    fs::write(project.join("index.js"), "x").unwrap();

    let active_reason = || {
        let result = scan::run(&test_config(temp.path().to_path_buf()));
        let entry = project_entries(&result)[0];
        assert_eq!(entry.active, Some(true));
        entry.active_reason.clone().unwrap()
    };
    assert!(active_reason().starts_with("source modified"));

    let now = chrono::Utc::now().timestamp();
    fs::write(
        logs.join("HEAD"),
        format!("0 1 dev <dev@example.com> {now} +0000\tcommit: x\n"),
    )
    .unwrap();
    assert!(active_reason().starts_with("git activity"));
}

#[test]
fn detects_node_modules_in_project() {
    let temp = tmpdir();
    let project = temp.path().join("my-project");
    let node_modules = project.join("node_modules");
    let fake_package = node_modules.join("fake-pkg");

    fs::create_dir_all(&fake_package).unwrap();
    fs::write(project.join("package.json"), r#"{"name": "my-project"}"#).unwrap();
    fs::write(fake_package.join("index.js"), "module.exports = {}").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "my-project");
    assert_eq!(projects[0].category, BloatCategory::ProjectArtifacts);
    assert!(projects[0].size_bytes > 0);
}

#[test]
fn detects_cargo_target_in_rust_project() {
    let temp = tmpdir();
    let project = temp.path().join("my-crate");
    let debug = project.join("target").join("debug");

    fs::create_dir_all(&debug).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"my-crate\"\nversion = \"0.1.0\"",
    )
    .unwrap();
    fs::write(debug.join("my-crate"), "fake binary content here").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "my-crate");
    assert_eq!(projects[0].category, BloatCategory::ProjectArtifacts);
}

#[test]
fn skips_nested_node_modules_in_monorepo() {
    let temp = tmpdir();
    let root = temp.path().join("monorepo");
    let root_nm = root.join("node_modules");
    let pkg_a = root.join("packages").join("pkg-a");
    let nested_nm = pkg_a.join("node_modules");

    fs::create_dir_all(&root_nm).unwrap();
    fs::create_dir_all(&nested_nm).unwrap();
    fs::write(root.join("package.json"), r#"{"name": "monorepo"}"#).unwrap();
    fs::write(pkg_a.join("package.json"), r#"{"name": "pkg-a"}"#).unwrap();
    fs::write(root_nm.join("dep.js"), "x").unwrap();
    fs::write(nested_nm.join("dep.js"), "y").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    // should only detect the root node_modules, not the nested one
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "monorepo");
}

#[test]
fn outer_artifact_does_not_hide_other_kinds_below_it() {
    let temp = tmpdir();
    let code = temp.path().join("code");
    let api = code.join("api");
    for dir in [
        code.join("__pycache__"),
        code.join("web").join("node_modules"),
        api.join("target"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("file"), "x").unwrap();
    }
    fs::write(api.join("Cargo.toml"), "[package]\nname = \"api\"").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    assert_eq!(project_entries(&result).len(), 3);
}

#[test]
fn detects_python_venv() {
    let temp = tmpdir();
    let project = temp.path().join("my-python-project");
    let site_packages = project
        .join(".venv")
        .join("lib")
        .join("python3.11")
        .join("site-packages");

    fs::create_dir_all(&site_packages).unwrap();
    fs::write(project.join("requirements.txt"), "requests==2.28.0").unwrap();
    fs::write(site_packages.join("requests.py"), "# fake").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].category, BloatCategory::ProjectArtifacts);
    assert!(projects[0].cleanup_hint.as_ref().unwrap().contains("venv"));
}

#[test]
fn detects_pytest_cache() {
    let temp = tmpdir();
    let project = temp.path().join("my-test-project");
    let cache = project.join(".pytest_cache");

    fs::create_dir_all(&cache).unwrap();
    fs::write(project.join("pyproject.toml"), "[project]\nname = \"test\"").unwrap();
    fs::write(cache.join("README.md"), "pytest cache").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].category, BloatCategory::ProjectArtifacts);
}

#[test]
fn falls_back_to_directory_name_when_manifest_has_no_name() {
    let temp = tmpdir();
    let project = temp.path().join("unnamed-project");
    let node_modules = project.join("node_modules");

    fs::create_dir_all(&node_modules).unwrap();
    // package.json exists but has no name field
    fs::write(project.join("package.json"), r#"{"version": "1.0.0"}"#).unwrap();
    fs::write(node_modules.join("dep.js"), "x").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    assert_eq!(projects.len(), 1);
    // should fall back to directory name
    assert_eq!(projects[0].name, "unnamed-project");
}

#[test]
fn does_not_detect_target_without_cargo_toml() {
    let temp = tmpdir();
    let target = temp.path().join("not-rust").join("target");

    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("output.txt"), "build output").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    // should NOT detect as artifact since there's no Cargo.toml
    assert!(project_entries(&result).is_empty());
}

// ============================================================================
// .NET bin/obj detection tests
// ============================================================================

#[test]
fn detects_dotnet_bin_obj_with_csproj() {
    let temp = tmpdir();
    let project = temp.path().join("MyApp");
    let bin = project.join("bin").join("Debug").join("net8.0");
    let obj = project.join("obj").join("Debug").join("net8.0");

    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&obj).unwrap();
    fs::write(project.join("MyApp.csproj"), "<Project></Project>").unwrap();
    fs::write(bin.join("MyApp.dll"), "fake dll").unwrap();
    fs::write(obj.join("MyApp.cache"), "fake cache").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let projects = project_entries(&result);

    assert!(
        !projects.is_empty(),
        "expected at least 1 .NET artifact, got 0"
    );
    assert!(
        projects
            .iter()
            .any(|e| e.cleanup_hint.as_ref().unwrap().contains("dotnet")),
        "expected dotnet cleanup hint"
    );
}

#[test]
fn does_not_detect_bin_without_dotnet_project() {
    let temp = tmpdir();
    let project = temp.path().join("some-tool");

    fs::create_dir_all(project.join("bin")).unwrap();
    fs::create_dir_all(project.join("obj")).unwrap();
    fs::write(project.join("bin").join("tool.sh"), "#!/bin/bash").unwrap();
    fs::write(project.join("obj").join("data.o"), "fake object").unwrap();

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    assert!(
        project_entries(&result).is_empty(),
        "bin/obj without .csproj should not be detected"
    );
}
