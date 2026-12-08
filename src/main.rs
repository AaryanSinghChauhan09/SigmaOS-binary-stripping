#![forbid(unsafe_code)]
//! SigmaOS-binary-stripping — CLI over real strip(1).
//!
//! Commands:
//!   strip <file|dir> [--mode MODE] [--keep-build-id] [--no-backup] [--dry-run]
//!   scan <dir>                          list ELF files + sizes
//!   restore <file>                      restore .sigmaos-bak backup
//!
//! Modes: all (default), unneeded, debug, distro.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use binary_stripping::{scan, strip_file, strip_tree, StripMode};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-strip: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: sigmaos-strip <strip|scan|restore> ...\n\
         \x20 strip <path> [--mode all|unneeded|debug|distro] [--keep-build-id] [--no-backup] [--dry-run]\n\
         \x20 scan <dir>\n\
         \x20 restore <file>"
    );
    ExitCode::from(2)
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix(&format!("{name}=")).map(|v| v.to_string()))
        })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "strip" => {
            let Some(target) = args.get(1) else {
                return usage();
            };
            let mode = flag_value(&args, "--mode")
                .and_then(|m| StripMode::parse(&m))
                .unwrap_or(StripMode::Distro);
            let keep_build_id = has_flag(&args, "--keep-build-id");
            let backup = !has_flag(&args, "--no-backup");
            let dry_run = has_flag(&args, "--dry-run");
            let path = PathBuf::from(target);
            if !path.exists() {
                return fail(format!("{target}: no such file or directory"));
            }
            if path.is_dir() {
                match strip_tree(&path, mode, keep_build_id, backup, dry_run) {
                    Ok(results) => {
                        let (before, after) = binary_stripping::total_saved(&results);
                        for r in &results {
                            println!(
                                "{}\t{} -> {} B (saved {} B, {:.1}%)",
                                r.path.display(),
                                r.before,
                                r.after,
                                r.saved(),
                                r.pct()
                            );
                        }
                        println!("total: {} files, {before} -> {after} B", results.len());
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("strip failed: {e}")),
                }
            } else if dry_run {
                match std::fs::metadata(&path) {
                    Ok(m) => {
                        println!("{}\t{} B (dry-run)", path.display(), m.len());
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("stat failed: {e}")),
                }
            } else {
                match strip_file(&path, mode, keep_build_id, backup) {
                    Ok(r) => {
                        println!(
                            "{}: {} -> {} B (saved {} B, {:.1}%)",
                            r.path.display(),
                            r.before,
                            r.after,
                            r.saved(),
                            r.pct()
                        );
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(format!("strip failed: {e}")),
                }
            }
        }
        "scan" => {
            let Some(dir) = args.get(1) else {
                return usage();
            };
            match scan(Path::new(dir)) {
                Ok(files) => {
                    let mut total = 0u64;
                    for (p, size) in &files {
                        println!("{}\t{}", p.display(), size);
                        total += size;
                    }
                    println!("total: {} ELF files, {total} bytes", files.len());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("scan failed: {e}")),
            }
        }
        "restore" => {
            let Some(file) = args.get(1) else {
                return usage();
            };
            let p = Path::new(file);
            let bak = p.with_extension("sigmaos-bak");
            if !bak.exists() {
                return fail(format!("no backup at {}", bak.display()));
            }
            match std::fs::copy(&bak, p) {
                Ok(_) => {
                    println!("restored {}", p.display());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("restore failed: {e}")),
            }
        }
        _ => usage(),
    }
}
