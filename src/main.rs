use clap::Parser;
use heft::audit;
use heft::clean;
use heft::cli::{CleanCategory, Cli, Command, SortOrder};
use heft::config::Config;
use heft::report;
use heft::scan;
use heft::scan::detector::BloatCategory;
use heft::store::diff::{DiffResult, DiffType};
use heft::store::snapshot::Store;
use heft::util;
use std::collections::HashMap;

fn print_diff(result: &DiffResult) {
    let from_date = chrono::DateTime::from_timestamp(result.from_timestamp, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let to_date = chrono::DateTime::from_timestamp(result.to_timestamp, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "unknown".to_string());

    println!("\nComparing snapshots:");
    println!("  From: #{} ({from_date})", result.from_id);
    println!("  To:   #{} ({to_date})", result.to_id);
    println!();

    if result.entries.is_empty() {
        println!("No changes detected.");
        return;
    }

    // group entries by category
    let mut by_category: HashMap<BloatCategory, Vec<&heft::store::diff::DiffEntry>> =
        HashMap::new();
    for entry in &result.entries {
        by_category.entry(entry.category).or_default().push(entry);
    }

    // sort categories for consistent output
    let mut categories: Vec<_> = by_category.keys().collect();
    categories.sort_by_key(|c| c.label());

    for category in categories {
        let Some(entries) = by_category.get(category) else {
            continue;
        };

        println!("{}:", category.label());

        let mut grew: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e.diff_type, DiffType::Grew))
            .collect();
        let mut shrank: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e.diff_type, DiffType::Shrank))
            .collect();
        let mut new: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e.diff_type, DiffType::New))
            .collect();
        let mut gone: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e.diff_type, DiffType::Gone))
            .collect();

        grew.sort_by_key(|e| -(e.delta));
        shrank.sort_by_key(|e| e.delta);
        new.sort_by_key(|e| -(e.delta));
        gone.sort_by_key(|e| e.delta);

        for entry in grew {
            println!(
                "  [+] {} grew {} -> {} (+{})",
                entry.name,
                util::format_bytes(entry.old_size),
                util::format_bytes(entry.new_size),
                util::format_bytes(entry.delta.unsigned_abs())
            );
        }

        for entry in shrank {
            println!(
                "  [-] {} shrank {} -> {} (-{})",
                entry.name,
                util::format_bytes(entry.old_size),
                util::format_bytes(entry.new_size),
                util::format_bytes(entry.delta.unsigned_abs())
            );
        }

        for entry in new {
            println!(
                "  [new] {} appeared ({})",
                entry.name,
                util::format_bytes(entry.new_size)
            );
        }

        for entry in gone {
            println!(
                "  [gone] {} cleaned up (was {})",
                entry.name,
                util::format_bytes(entry.old_size)
            );
        }

        println!();
    }

    // net change summary
    if result.net_change >= 0 {
        println!(
            "Net change: +{} of new bloat",
            util::format_bytes(result.net_change.unsigned_abs())
        );
    } else {
        println!(
            "Net change: {} freed",
            util::format_bytes(result.net_change.unsigned_abs())
        );
    }
}

/// Check if stdout is a terminal (for TUI decision).
#[cfg(feature = "tui")]
fn atty_check() -> bool {
    // crossterm (already a dependency) can tell us if we're in a terminal
    // but the simplest approach: try to use the same FFI as spinner.rs
    #[cfg(unix)]
    {
        extern "C" {
            fn isatty(fd: i32) -> i32;
        }
        unsafe { isatty(1) != 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        None => {
            let config = Config::from_bare_cli(cli.root.clone());
            heft::default::run_default(&cli, config);
        }
        Some(Command::Scan(args)) => {
            let config = Config::from_scan_args(&args);
            let mut result = scan::run(&config);

            if args.sort == SortOrder::Staleness {
                result.entries.sort_by(|a, b| {
                    let sa = a.staleness_score.unwrap_or(0.0);
                    let sb = b.staleness_score.unwrap_or(0.0);
                    sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
                });
            }

            heft::safety::classify_all(&mut result.entries);

            match Store::open() {
                Ok(mut store) => {
                    if let Err(e) = store.save_snapshot(&result) {
                        if config.verbose {
                            eprintln!("warning: failed to save snapshot: {e}");
                        }
                    }
                }
                Err(e) => {
                    if config.verbose {
                        eprintln!("warning: failed to open snapshot store: {e}");
                    }
                }
            }

            if config.json_output {
                println!("{}", report::json::render(&result));
            } else if args.sort == SortOrder::Staleness {
                // flat staleness ranked output (table renderer would re-group by category)
                heft::summary::print_summary(&result.entries);
            } else {
                report::print(&result, &config);
            }
        }
        Some(Command::Report(args)) => {
            let store = match Store::open() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Error opening snapshot store: {e}");
                    std::process::exit(1);
                }
            };

            if args.list {
                match store.list_snapshots() {
                    Ok(snapshots) => {
                        if snapshots.is_empty() {
                            println!("No snapshots found. Run 'heft scan' to create one.");
                        } else {
                            println!("Snapshots:");
                            println!(
                                "{:<6} {:<20} {:<12} {:<12}",
                                "ID", "Date", "Total", "Reclaimable"
                            );
                            println!("{}", "-".repeat(60));

                            for snapshot in snapshots {
                                let datetime =
                                    chrono::DateTime::from_timestamp(snapshot.timestamp, 0)
                                        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                        .unwrap_or_else(|| "unknown".to_string());

                                let total = util::format_bytes(snapshot.total_bytes);
                                let reclaimable = util::format_bytes(snapshot.reclaimable_bytes);

                                println!(
                                    "{:<6} {:<20} {:<12} {:<12}",
                                    snapshot.id, datetime, total, reclaimable
                                );
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("Error listing snapshots: {e}");
                        std::process::exit(1);
                    }
                }
            } else {
                let snapshot_result = if let Some(id_str) = &args.id {
                    let id: i64 = id_str.parse().unwrap_or_else(|_| {
                        eprintln!("Invalid snapshot ID: '{id_str}'. Must be a number.");
                        std::process::exit(1);
                    });
                    store.get_snapshot(id)
                } else {
                    store.get_latest_snapshot()
                };

                match snapshot_result {
                    Ok(Some(snapshot)) => {
                        let entries = match store.load_snapshot_entries(snapshot.id) {
                            Ok(e) => e,
                            Err(e) => {
                                eprintln!("Error loading snapshot entries: {e}");
                                std::process::exit(1);
                            }
                        };

                        let scan_result = scan::ScanResult {
                            entries,
                            diagnostics: vec![],
                            duration_ms: Some(snapshot.scan_duration_ms as u128),
                            detector_timings: vec![],
                            peak_memory_bytes: snapshot.peak_memory_bytes,
                            detector_memory: vec![],
                        };

                        if args.json {
                            println!("{}", report::json::render(&scan_result));
                        } else {
                            print!("{}", report::table::render(&scan_result));

                            let datetime = chrono::DateTime::from_timestamp(snapshot.timestamp, 0)
                                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                .unwrap_or_else(|| "unknown".to_string());

                            println!("\nsnapshot: {} ({datetime})", snapshot.id);
                            println!(
                                "scan duration: {:.2}s",
                                snapshot.scan_duration_ms as f64 / 1000.0
                            );
                            if let Some(mem) = snapshot.peak_memory_bytes {
                                println!(
                                    "peak memory: {:.1} MB",
                                    mem as f64 / 1_024_f64 / 1_024_f64
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        eprintln!("No snapshots found. Run 'heft scan' to create one.");
                        std::process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("Error loading snapshot: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
        Some(Command::Clean(args)) => {
            let mut config = Config::from_clean_args(&args);

            // handle --active-window override
            if let Some(ref window_str) = args.active_window {
                if window_str == "0s" || window_str == "0" {
                    config.activity.enable_git = false;
                    config.activity.enable_mtime = false;
                    config.activity.check_processes = false;
                } else if let Ok(d) = humantime::parse_duration(window_str) {
                    config.activity.window = d;
                } else {
                    eprintln!("Invalid active window: '{window_str}'. Use e.g. '7d', '24h', '0s'.");
                    std::process::exit(1);
                }
            }

            let mut scan_result = scan::run(&config);
            heft::safety::classify_all(&mut scan_result.entries);

            let mode = if args.dry_run {
                clean::CleanMode::DryRun
            } else if args.yes {
                clean::CleanMode::Execute
            } else {
                clean::CleanMode::Interactive
            };

            let category_filter = args.category.map(|cats| {
                cats.into_iter()
                    .map(|c| match c {
                        CleanCategory::ProjectArtifacts => {
                            heft::scan::detector::BloatCategory::ProjectArtifacts
                        }
                        CleanCategory::ContainerData => {
                            heft::scan::detector::BloatCategory::ContainerData
                        }
                        CleanCategory::PackageCache => {
                            heft::scan::detector::BloatCategory::PackageCache
                        }
                        CleanCategory::IdeData => heft::scan::detector::BloatCategory::IdeData,
                        CleanCategory::SystemCache => {
                            heft::scan::detector::BloatCategory::SystemCache
                        }
                        CleanCategory::Other => heft::scan::detector::BloatCategory::Other,
                        CleanCategory::LargeFile => heft::scan::detector::BloatCategory::LargeFile,
                    })
                    .collect()
            });

            let clean_opts = clean::CleanOptions {
                category_filter,
                include_active: args.include_active,
                stale_only: args.stale,
                safe_only: mode != clean::CleanMode::Interactive && !args.include_caution,
                include_volumes: args.include_volumes,
            };
            let clean_result = clean::run(&scan_result, mode, clean_opts);

            if !matches!(mode, clean::CleanMode::Interactive) {
                for item in &clean_result.deleted {
                    println!("{item}");
                }

                if !clean_result.errors.is_empty() {
                    eprintln!("\nerrors encountered:");
                    for error in &clean_result.errors {
                        eprintln!("  {error}");
                    }
                }

                let mb_freed = clean_result.bytes_freed as f64 / 1_024_f64 / 1_024_f64;
                if args.dry_run {
                    println!("\nwould free: {mb_freed:.2} MB");
                } else {
                    println!("\nfreed: {mb_freed:.2} MB");
                }
            } else if !clean_result.errors.is_empty() {
                eprintln!("\nerrors encountered:");
                for error in &clean_result.errors {
                    eprintln!("  {error}");
                }
            }
        }
        Some(Command::Diff(args)) => {
            use heft::store::diff;

            let store = match Store::open() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Error opening snapshot store: {e}");
                    std::process::exit(1);
                }
            };

            // validate that --from and --to are used together
            if args.from.is_some() != args.to.is_some() {
                eprintln!("Both --from and --to must be specified together.");
                std::process::exit(1);
            }

            let (from_id, to_id) = if let (Some(from_str), Some(to_str)) = (&args.from, &args.to) {
                let from: i64 = from_str.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid 'from' snapshot ID: '{from_str}'. Must be a number.");
                    std::process::exit(1);
                });
                let to: i64 = to_str.parse().unwrap_or_else(|_| {
                    eprintln!("Invalid 'to' snapshot ID: '{to_str}'. Must be a number.");
                    std::process::exit(1);
                });
                (from, to)
            } else {
                match store.list_snapshots() {
                    Ok(snapshots) => {
                        if snapshots.len() < 2 {
                            eprintln!("Need at least 2 snapshots to compare. Run 'heft scan' a few times.");
                            std::process::exit(1);
                        }
                        (snapshots[1].id, snapshots[0].id)
                    }
                    Err(e) => {
                        eprintln!("Error loading snapshots: {e}");
                        std::process::exit(1);
                    }
                }
            };

            let from_snapshot = match store.get_snapshot(from_id) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    eprintln!("Snapshot {from_id} not found");
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("Error loading snapshot {from_id}: {e}");
                    std::process::exit(1);
                }
            };

            let to_snapshot = match store.get_snapshot(to_id) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    eprintln!("Snapshot {to_id} not found");
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("Error loading snapshot {to_id}: {e}");
                    std::process::exit(1);
                }
            };

            let from_entries = match store.load_snapshot_entries(from_id) {
                Ok(entries) => entries,
                Err(e) => {
                    eprintln!("Error loading entries for snapshot {from_id}: {e}");
                    std::process::exit(1);
                }
            };

            let to_entries = match store.load_snapshot_entries(to_id) {
                Ok(entries) => entries,
                Err(e) => {
                    eprintln!("Error loading entries for snapshot {to_id}: {e}");
                    std::process::exit(1);
                }
            };

            let diff_result = diff::compare_entries(
                &from_entries,
                &to_entries,
                from_id,
                to_id,
                from_snapshot.timestamp,
                to_snapshot.timestamp,
            );

            print_diff(&diff_result);
        }
        Some(Command::Audit(args)) => {
            let roots = args.roots.unwrap_or_else(|| {
                heft::platform::home_dir()
                    .map(|h| vec![h])
                    .unwrap_or_default()
            });

            let (custom_rules, min_size) = heft::config::load_audit_config();

            let config = audit::AuditConfig {
                roots,
                cross_mount: args.cross_mount,
                min_entry_size: min_size.unwrap_or(10 * 1024 * 1024),
                custom_rules,
                export: args.export.clone(),
                save: args.save,
            };

            let result = audit::run(&config);

            // save audit snapshot if requested
            if args.save {
                match Store::open() {
                    Ok(mut store) => match store.save_audit(&result) {
                        Ok(id) => eprintln!("Audit saved as snapshot #{id}"),
                        Err(e) => eprintln!("Warning: failed to save audit: {e}"),
                    },
                    Err(e) => eprintln!("Warning: failed to open store: {e}"),
                }
            }

            match args.export.as_deref() {
                Some("json") => {
                    let mut stdout = std::io::stdout().lock();
                    if let Err(e) = audit::export::export_json(&result, &mut stdout) {
                        eprintln!("Error: {e}");
                        std::process::exit(1);
                    }
                }
                Some("csv") => {
                    let mut stdout = std::io::stdout().lock();
                    if let Err(e) = audit::export::export_csv(&result, &mut stdout) {
                        eprintln!("Error: {e}");
                        std::process::exit(1);
                    }
                }
                Some(fmt) => {
                    eprintln!("Unknown export format: '{fmt}'. Use 'json' or 'csv'.");
                    std::process::exit(1);
                }
                None => {
                    #[cfg(feature = "tui")]
                    {
                        // launch TUI if stdout is a terminal
                        if atty_check() {
                            if let Err(e) = heft::tui::run_interactive(&result) {
                                eprintln!("TUI error: {e}");
                                // fallback to summary
                                audit::export::print_summary(&result);
                            }
                        } else {
                            audit::export::print_summary(&result);
                        }
                    }

                    #[cfg(not(feature = "tui"))]
                    {
                        audit::export::print_summary(&result);
                    }
                }
            }
        }
    }
}
