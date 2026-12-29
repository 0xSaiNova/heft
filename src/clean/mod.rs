//! Cleanup engine.
//!
//! Executes cleanup operations based on scan results:
//! - Dry run mode (default): shows what would be deleted
//! - Execute mode: performs actual deletion with logging
//!
//! Supports:
//! - Filesystem deletions for project artifacts and caches
//! - Docker commands for specific objects
//!
//! Never deletes Docker volumes without explicit opt-in.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::platform;
use crate::scan::{
    detector::{BloatCategory, BloatEntry, Location},
    ScanResult,
};
use crate::util;

#[derive(Copy, Clone, PartialEq)]
pub enum CleanMode {
    DryRun,
    Interactive,
    Execute,
}

pub struct CleanOptions {
    pub category_filter: Option<Vec<BloatCategory>>,
    pub include_active: bool,
    pub stale_only: bool,
    pub safe_only: bool,
    pub include_volumes: bool,
}

pub struct CleanResult {
    pub deleted: Vec<String>,
    pub errors: Vec<String>,
    pub bytes_freed: u64,
}

pub fn run(result: &ScanResult, mode: CleanMode, opts: CleanOptions) -> CleanResult {
    let mut clean_result = CleanResult {
        deleted: Vec::new(),
        errors: Vec::new(),
        bytes_freed: 0,
    };

    // filter entries: apply aggregate, category, and activity filters separately
    // so only genuinely activity-protected entries get reported as such
    let filtered: Vec<&BloatEntry> = result
        .entries
        .iter()
        .filter(|entry| {
            if let Location::Aggregate(ref name) = entry.location {
                if !is_docker_aggregate(name) {
                    return false;
                }
            }
            if let Some(ref filter) = opts.category_filter {
                if !filter.contains(&entry.category) {
                    return false;
                }
            }
            if opts.stale_only && entry.staleness_score.unwrap_or(0.0) <= 0.0 {
                return false;
            }
            // skip entries marked as informational-only (e.g. WSL2 vhdx disks).
            // these are useful in scan output but should never be in the clean path.
            if entry.reclaimable_bytes == 0 {
                return false;
            }
            true
        })
        .collect();

    let (entries, protected): (Vec<&&BloatEntry>, Vec<&&BloatEntry>) = if opts.include_active {
        (filtered.iter().collect(), Vec::new())
    } else {
        filtered
            .iter()
            .partition(|entry| entry.active != Some(true))
    };

    let (entries, skipped): (Vec<&&BloatEntry>, Vec<&&BloatEntry>) =
        entries.into_iter().partition(|entry| {
            if is_docker_volumes(&entry.location) {
                opts.include_volumes
            } else {
                !opts.safe_only || crate::safety::is_safe_tier(entry)
            }
        });
    for entry in &skipped {
        let reason = entry
            .safety
            .as_ref()
            .map_or("not classified", |s| s.reason.as_str());
        let flag = if is_docker_volumes(&entry.location) {
            "--include-volumes"
        } else {
            "--include-caution"
        };
        eprintln!(
            "[skipped] {} ({reason}), needs {flag}",
            location_display(&entry.location)
        );
    }

    // process based on mode - match once instead of per entry
    match mode {
        CleanMode::DryRun => {
            for entry in &entries {
                let location_str = location_display(&entry.location);
                clean_result
                    .deleted
                    .push(format!("[dry-run] would delete: {location_str}"));
                clean_result.bytes_freed += entry.reclaimable_bytes;
            }
            for entry in &protected {
                let location_str = location_display(&entry.location);
                let reason = entry.active_reason.as_deref().unwrap_or("active project");
                eprintln!("[protected] {location_str} ({reason})");
            }
        }
        CleanMode::Interactive => {
            // group by category
            use std::collections::HashMap;
            let mut by_category: HashMap<BloatCategory, Vec<&BloatEntry>> = HashMap::new();
            for entry in &entries {
                by_category.entry(entry.category).or_default().push(entry);
            }

            if by_category.is_empty() {
                println!("No items to clean.");
                return clean_result;
            }

            // calculate totals
            let total_bytes: u64 = entries.iter().map(|e| e.reclaimable_bytes).sum();

            println!(
                "\nFound {} reclaimable across {} categories:\n",
                util::format_bytes(total_bytes),
                by_category.len()
            );

            // sort categories for consistent display order
            let mut categories: Vec<_> = by_category.iter().collect();
            categories.sort_by_key(|(cat, _)| category_sort_order(cat));

            // prompt per category
            for (category, entries) in categories {
                let cat_bytes: u64 = entries.iter().map(|e| e.reclaimable_bytes).sum();
                let cat_items = entries.len();

                println!(
                    "{}: {} ({} items)",
                    category.as_str(),
                    util::format_bytes(cat_bytes),
                    cat_items
                );

                print!("  Delete? [y/n]: ");
                use std::io::{self, Write};
                if io::stdout().flush().is_err() {
                    eprintln!("Error: failed to write to stdout");
                    continue;
                }

                let mut input = String::new();
                if io::stdin().read_line(&mut input).is_err() {
                    eprintln!("Error: failed to read from stdin");
                    continue;
                }

                if input.trim().eq_ignore_ascii_case("y") {
                    // delete this category
                    for entry in entries {
                        match delete_entry(entry) {
                            Ok(msg) => {
                                clean_result.deleted.push(msg);
                                clean_result.bytes_freed += entry.reclaimable_bytes;
                            }
                            Err(e) => {
                                clean_result.errors.push(e);
                            }
                        }
                    }
                } else {
                    println!("  Skipped");
                }
                println!();
            }

            if clean_result.bytes_freed > 0 {
                println!("Freed {}", util::format_bytes(clean_result.bytes_freed));
            }
        }
        CleanMode::Execute => {
            for entry in entries {
                match delete_entry(entry) {
                    Ok(msg) => {
                        clean_result.deleted.push(msg);
                        clean_result.bytes_freed += entry.reclaimable_bytes;
                    }
                    Err(e) => {
                        clean_result.errors.push(e);
                    }
                }
            }
        }
    }

    clean_result
}

fn delete_entry(entry: &BloatEntry) -> Result<String, String> {
    match &entry.location {
        Location::FilesystemPath(path) => delete_filesystem_path(path),
        Location::DockerObject(obj_id) => delete_docker_object(obj_id),
        Location::Aggregate(name) => delete_docker_aggregate(name),
    }
}

fn is_docker_volumes(location: &Location) -> bool {
    matches!(location, Location::Aggregate(name) if name == "Local Volumes")
}

fn is_docker_aggregate(name: &str) -> bool {
    matches!(
        name,
        "Images" | "Containers" | "Local Volumes" | "Build Cache"
    )
}

fn delete_filesystem_path(path: &Path) -> Result<String, String> {
    // validate path is in a safe location before deletion (issue #59)
    validate_deletion_path(path)?;

    // security: use symlink_metadata to avoid following symlinks (issue #55)
    // this also mitigates TOCTOU attacks where a directory could be replaced
    // with a symlink between scan and clean operations (issue #56)
    let metadata = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to get metadata for {}: {}", path.display(), e))?;

    // refuse to delete symlinks - prevents deletion of symlink targets
    // which could be anywhere on the filesystem (including system directories)
    if metadata.is_symlink() {
        return Err(format!(
            "refusing to delete symlink: {} (security: could point anywhere)",
            path.display()
        ));
    }

    // now safe to delete - we know it's not a symlink
    let result = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };

    match result {
        Ok(_) => Ok(format!("deleted: {}", path.display())),
        Err(e) => Err(format!("failed to delete {}: {}", path.display(), e)),
    }
}

/// Validates that a path is safe to delete.
///
/// Checks:
/// - Path must be absolute
/// - Path must be under user's home directory or temp directories
/// - Path must not be the home directory itself
///
/// Note: Does NOT follow symlinks. The symlink check in delete_filesystem_path()
/// handles symlink cases separately for security (issues #55, #56).
fn validate_deletion_path(path: &Path) -> Result<(), String> {
    // path must be absolute
    if !path.is_absolute() {
        return Err(format!(
            "refusing to delete relative path: {} (security: must be absolute)",
            path.display()
        ));
    }

    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "refusing to delete path containing '..': {} (security: could escape home)",
            path.display()
        ));
    }

    // check if path is under home directory
    // note: using starts_with on the path directly, not canonicalizing
    // this avoids following symlinks and handles non-existent paths correctly
    if let Some(home) = platform::home_dir() {
        if path.starts_with(&home) {
            // path is under home, but make sure it's not home itself
            if path == home {
                return Err(format!(
                    "refusing to delete home directory: {} (security: too dangerous)",
                    path.display()
                ));
            }
            return Ok(());
        }
    }

    // allow the OS temp directory. std::env::temp_dir() returns the
    // platform native temp path ($TMPDIR on macOS which is /var/folders/...,
    // %TEMP% on Windows, /tmp on most Linux).
    let tmp = std::env::temp_dir();
    if path.starts_with(&tmp) {
        return Ok(());
    }

    // hardcoded fallbacks for unix where $TMPDIR may not match /tmp
    #[cfg(unix)]
    {
        if path.starts_with("/tmp") || path.starts_with("/private/tmp") {
            return Ok(());
        }
    }

    // path is not under home or temp - refuse to delete
    Err(format!(
        "refusing to delete path outside home directory: {} (security: not in safe location)",
        path.display()
    ))
}

fn delete_docker_object(obj_id: &str) -> Result<String, String> {
    let output = Command::new("docker")
        .arg("rmi")
        .arg("-f")
        .arg("--")
        .arg(obj_id)
        .output();

    match output {
        Ok(result) if result.status.success() => Ok(format!("deleted docker image: {obj_id}")),
        Ok(result) => {
            let stderr = String::from_utf8_lossy(&result.stderr);
            Err(format!(
                "docker cleanup failed for {}: {}",
                obj_id,
                stderr.trim()
            ))
        }
        Err(e) => Err(format!("failed to run docker command for {obj_id}: {e}")),
    }
}

fn delete_docker_aggregate(aggregate_type: &str) -> Result<String, String> {
    // map aggregate type to docker prune command
    let (subcommand, extra_args) = match aggregate_type {
        "Images" => ("image", vec!["prune", "-a", "-f"]),
        "Containers" => ("container", vec!["prune", "-f"]),
        "Local Volumes" => ("volume", vec!["prune", "-f"]),
        "Build Cache" => ("builder", vec!["prune", "-a", "-f"]),
        _ => return Err(format!("unknown docker aggregate type: {aggregate_type}")),
    };

    let mut cmd = Command::new("docker");
    cmd.arg(subcommand);
    for arg in extra_args {
        cmd.arg(arg);
    }

    let output = cmd.output();

    match output {
        Ok(result) if result.status.success() => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            Ok(format!(
                "cleaned docker {}: {}",
                aggregate_type.to_lowercase(),
                stdout.trim()
            ))
        }
        Ok(result) => {
            let stderr = String::from_utf8_lossy(&result.stderr);
            Err(format!(
                "docker cleanup failed for {}: {}",
                aggregate_type,
                stderr.trim()
            ))
        }
        Err(e) => Err(format!(
            "failed to run docker command for {aggregate_type}: {e}"
        )),
    }
}

fn location_display(location: &Location) -> String {
    match location {
        Location::FilesystemPath(path) => path.display().to_string(),
        Location::DockerObject(obj) => format!("docker:{obj}"),
        Location::Aggregate(name) => name.clone(),
    }
}

fn category_sort_order(category: &BloatCategory) -> u8 {
    match category {
        BloatCategory::ProjectArtifacts => 0,
        BloatCategory::PackageCache => 1,
        BloatCategory::ContainerData => 2,
        BloatCategory::IdeData => 3,
        BloatCategory::SystemCache => 4,
        BloatCategory::Other => 5,
        BloatCategory::LargeFile => 6,
    }
}
