//! Default flow orchestrator for bare `heft` invocation.

use std::io::IsTerminal;

use crate::big;
use crate::clean;
use crate::cli::Cli;
use crate::config::Config;
use crate::report;
use crate::scan::{self, ScanResult};
use crate::staleness::compute_staleness;
use crate::store::snapshot::Store;
use crate::summary;
use crate::util::parse_size;

pub fn run_default(cli: &Cli, config: Config) {
    let min_bytes = parse_size(&cli.min_size).unwrap_or_else(|e| {
        eprintln!("Invalid --min-size: {e}");
        std::process::exit(1);
    });

    let is_tty = std::io::stderr().is_terminal();

    // run detector scan (prints per-detector progress lines when interactive)
    let mut result = scan::run(&config);

    // find big files outside detector coverage, capped at 10 seconds.
    // on large disks the full walk can take minutes — partial results are
    // better than hanging.
    let big_file_timeout = std::time::Duration::from_secs(10);
    let spinner = if is_tty && !config.json_output {
        crate::spinner::Spinner::start("Scanning large files...")
    } else {
        None
    };
    let big_result = big::find_big_files(&config.roots, min_bytes, big_file_timeout);
    if let Some(sp) = spinner {
        sp.stop();
    }
    if is_tty && !config.json_output {
        let label = if big_result.partial {
            "partial"
        } else {
            "done"
        };
        eprintln!(
            "  \x1b[32m✓\x1b[0m {:<12} {:>3} items                ({label})",
            "big files",
            big_result.files.len(),
        );
    }

    let mut big_files = big_result.files;
    big::dedup_big_files(&mut big_files, &result.entries);
    let mut new_entries: Vec<_> = big_files.into_iter().map(big::big_file_to_entry).collect();

    // check activity on big files so they get proper active protection.
    // without this, big files inside active projects would have active: None
    // and should_preselect couldn't protect them.
    let activity_results = crate::activity::check(&new_entries, &config.activity);
    for (i, ar) in activity_results.into_iter().enumerate() {
        new_entries[i].active = Some(ar.active);
        new_entries[i].active_reason = ar.reason;
    }

    // compute staleness only for the new big file entries
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let staleness_cfg = config.staleness.clone().unwrap_or_default();
    for mut entry in new_entries {
        entry.staleness_score = Some(compute_staleness(
            entry.size_bytes,
            entry.last_modified,
            now,
            &staleness_cfg,
        ));
        result.entries.push(entry);
    }

    // sort all entries by staleness descending
    result.entries.sort_by(|a, b| {
        let sa = a.staleness_score.unwrap_or(0.0);
        let sb = b.staleness_score.unwrap_or(0.0);
        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
    });

    // classify safety tiers (includes git status checks for project artifacts)
    crate::safety::classify_all(&mut result.entries);

    // save snapshot
    if let Ok(mut store) = Store::open() {
        let _ = store.save_snapshot(&result);
    }

    // json mode: print and exit
    if config.json_output {
        println!("{}", report::json::render(&result));
        return;
    }

    summary::print_summary(&result.entries);

    if cli.dry_run {
        return;
    }

    if !std::io::stdout().is_terminal() {
        return;
    }

    if cli.auto {
        let stale: Vec<_> = result
            .entries
            .iter()
            .filter(|e| crate::safety::should_preselect(e, cli.include_active))
            .cloned()
            .collect();
        if stale.is_empty() {
            println!("  Nothing stale to clean.");
            return;
        }
        confirm_and_clean(stale, cli.include_active);
        return;
    }

    // interactive prompt
    let auto_cleanable: u64 = result
        .entries
        .iter()
        .filter(|e| crate::safety::should_preselect(e, cli.include_active))
        .map(|e| e.reclaimable_bytes)
        .sum();
    summary::print_prompt(auto_cleanable);
    let key = read_key();
    match key.as_str() {
        "a" => {
            let stale: Vec<_> = result
                .entries
                .iter()
                .filter(|e| crate::safety::should_preselect(e, cli.include_active))
                .cloned()
                .collect();
            if stale.is_empty() {
                println!("  Nothing stale to clean.");
            } else {
                confirm_and_clean(stale, cli.include_active);
            }
        }
        "i" => {
            // only show entries that are actually deletable in the picker.
            // informational entries like WSL2 vhdx disks have reclaimable_bytes == 0.
            let cleanable: Vec<_> = result
                .entries
                .iter()
                .filter(|e| e.reclaimable_bytes > 0)
                .cloned()
                .collect();
            let picked = crate::picker::run_picker(&cleanable, cli.include_active);
            if !picked.is_empty() {
                confirm_and_clean(picked, cli.include_active);
            }
        }
        _ => {}
    }
}

fn confirm_and_clean(entries: Vec<crate::scan::detector::BloatEntry>, include_active: bool) {
    if entries.is_empty() {
        println!("  Nothing to clean.");
        return;
    }

    let total: u64 = entries.iter().map(|e| e.reclaimable_bytes).sum();
    println!(
        "\n  About to clean {} ({} items)",
        crate::util::format_bytes(total),
        entries.len()
    );
    print!("  Proceed? [y/N] ");
    use std::io::Write;
    let _ = std::io::stdout().flush();

    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_err() {
        return;
    }
    if !input.trim().eq_ignore_ascii_case("y") {
        println!("  Cancelled.");
        return;
    }

    // delete entries one at a time with live feedback so the user
    // sees progress. large directory trees (node_modules with 50k files)
    // can take minutes — printing each deletion as it happens avoids
    // the appearance of a frozen terminal.
    let mut bytes_freed: u64 = 0;
    let mut errors: Vec<String> = Vec::new();
    let total = entries.len();
    for (i, entry) in entries.iter().enumerate() {
        eprint!("  [{}/{}] cleaning {}...", i + 1, total, entry.name);
        let _ = std::io::stderr().flush();

        let mut selected = ScanResult::empty();
        selected.entries = vec![entry.clone()];
        let opts = clean::CleanOptions {
            category_filter: None,
            include_active,
            stale_only: false,
            safe_only: false,
            include_volumes: true,
        };
        let result = clean::run(&selected, clean::CleanMode::Execute, opts);
        if !result.errors.is_empty() {
            eprintln!(" \x1b[31mfailed\x1b[0m");
            errors.extend(result.errors);
        } else if result.bytes_freed > 0 {
            eprintln!(" \x1b[32mdone\x1b[0m");
            bytes_freed += result.bytes_freed;
        } else {
            // entry was silently skipped (e.g. filtered as protected)
            eprintln!(" \x1b[33mskipped\x1b[0m");
        }
    }
    for err in &errors {
        eprintln!("  error: {err}");
    }
    if bytes_freed > 0 {
        println!("\n  Freed {}", crate::util::format_bytes(bytes_freed));
    } else if errors.is_empty() {
        println!("\n  Nothing was deleted.");
    }
}

/// Read a single key from the terminal. Uses crossterm when available,
/// falls back to reading a line from stdin.
#[cfg(feature = "tui")]
fn read_key() -> String {
    use crossterm::event::{self, Event, KeyCode};
    if crossterm::terminal::enable_raw_mode().is_ok() {
        let result = match event::read() {
            Ok(Event::Key(key_event)) => match key_event.code {
                KeyCode::Char(c) => c.to_string(),
                KeyCode::Enter => "\n".to_string(),
                KeyCode::Esc => "q".to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let _ = crossterm::terminal::disable_raw_mode();
        println!();
        result
    } else {
        read_line_fallback()
    }
}

#[cfg(not(feature = "tui"))]
fn read_key() -> String {
    read_line_fallback()
}

fn read_line_fallback() -> String {
    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_ok() {
        input.trim().to_string()
    } else {
        String::new()
    }
}
