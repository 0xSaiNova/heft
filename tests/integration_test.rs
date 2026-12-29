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
fn detects_artifacts_only_next_to_their_project_file() {
    let temp = tmpdir();
    for (name, project_file, artifact) in [
        ("node", "package.json", "node_modules"),
        ("rust", "Cargo.toml", "target"),
        ("venv", "requirements.txt", ".venv"),
        ("pytest", "pyproject.toml", ".pytest_cache"),
        ("dotnet", "App.csproj", "bin"),
        ("not-rust", "notes.txt", "target"),
        ("not-dotnet", "notes.txt", "bin"),
    ] {
        let project = temp.path().join(name);
        fs::create_dir_all(project.join(artifact)).unwrap();
        fs::write(project.join(artifact).join("file"), "x").unwrap();
        fs::write(project.join(project_file), "").unwrap();
    }

    let result = scan::run(&test_config(temp.path().to_path_buf()));
    let mut found: Vec<_> = project_entries(&result).iter().map(|e| &e.name).collect();
    found.sort();
    assert_eq!(found, ["dotnet", "node", "pytest", "rust", "venv"]);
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
