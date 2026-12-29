use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use heft::big;
use heft::scan::detector::{BloatCategory, BloatEntry, Location};

const TEST_TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn finds_files_above_threshold() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-big")
        .tempdir()
        .unwrap();

    // 500 KB (below 1 MB threshold)
    let small = tmp.path().join("small.bin");
    fs::write(&small, vec![0u8; 500_000]).unwrap();

    // 5 MB (above threshold)
    let medium = tmp.path().join("medium.bin");
    fs::write(&medium, vec![0u8; 5_000_000]).unwrap();

    // 10 MB (above threshold)
    let large = tmp.path().join("large.bin");
    fs::write(&large, vec![0u8; 10_000_000]).unwrap();

    let result = big::find_big_files(&[tmp.path().to_path_buf()], 1_000_000, TEST_TIMEOUT);
    let paths: Vec<&PathBuf> = result.files.iter().map(|r| &r.path).collect();

    assert!(!paths.contains(&&small), "500KB file should be excluded");
    assert!(paths.contains(&&medium), "5MB file should be found");
    assert!(paths.contains(&&large), "10MB file should be found");
}

#[test]
fn does_not_follow_symlinks() {
    let tmp = tempfile::Builder::new()
        .prefix("heft-big")
        .tempdir()
        .unwrap();

    // create a large file outside the scan root
    let external = tempfile::Builder::new()
        .prefix("heft-big-ext")
        .tempdir()
        .unwrap();
    let external_file = external.path().join("huge.bin");
    fs::write(&external_file, vec![0u8; 5_000_000]).unwrap();

    // symlink to it from inside the scan root
    #[cfg(unix)]
    std::os::unix::fs::symlink(&external_file, tmp.path().join("link.bin")).unwrap();

    let result = big::find_big_files(&[tmp.path().to_path_buf()], 1_000_000, TEST_TIMEOUT);
    let paths: Vec<String> = result
        .files
        .iter()
        .map(|r| r.path.display().to_string())
        .collect();

    assert!(
        !paths.iter().any(|p| p.contains("huge.bin")),
        "symlink target should not appear in results"
    );
}

#[test]
fn dedup_removes_files_under_detector_paths() {
    let mut big_files = vec![
        big::BigFile {
            path: PathBuf::from("/home/user/project/target/debug/binary"),
            size_bytes: 50_000_000,
            mtime: None,
        },
        big::BigFile {
            path: PathBuf::from("/home/user/downloads/movie.mkv"),
            size_bytes: 2_000_000_000,
            mtime: None,
        },
    ];

    let detector_entries = vec![BloatEntry {
        category: BloatCategory::ProjectArtifacts,
        name: "project".to_string(),
        location: Location::FilesystemPath(PathBuf::from("/home/user/project/target")),
        size_bytes: 100_000_000,
        reclaimable_bytes: 100_000_000,
        last_modified: None,
        cleanup_hint: None,
        active: None,
        active_reason: None,
        staleness_score: None,
        safety: None,
    }];

    big::dedup_big_files(&mut big_files, &detector_entries);

    assert_eq!(big_files.len(), 1);
    assert!(big_files[0]
        .path
        .display()
        .to_string()
        .contains("movie.mkv"));
}
