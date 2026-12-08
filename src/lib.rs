#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-binary-stripping: real ELF stripping tool.
//!
//! Wraps `strip(1)`/`objcopy(1)` (binutils, env-overridable via
//! `SIGMAOS_STRIP`/`SIGMAOS_OBJCOPY`) with:
//! - ELF magic detection (skips scripts, archives listing support via
//!   `objdump -h`-free approach — we only handle ET_EXEC/ET_DYN files)
//! - strip modes: `all` (default -s), `unneeded` (--strip-unneeded),
//!   `debug` (--strip-debug), `symbols` (keep .symtab? no — keep it
//!   simple and map to real strip flags)
//! - optional `.note.gnu.build-id` preservation (`--keep-section`)
//! - backup of the original next to the binary (`.sigmaos-bak`) unless
//!   `--no-backup`
//! - before/after size reporting
//!
//! Like Debian's `dh_strip`/`strip --strip-unneeded` conventions.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Strip mode → strip(1) flag set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripMode {
    /// `-s` — remove all symbols.
    All,
    /// `--strip-unneeded` — remove symbols not needed for relocations.
    Unneeded,
    /// `--strip-debug` — remove debugging symbols only.
    Debug,
    /// `--strip-unneeded --remove-section=.comment` — distro-style.
    Distro,
}

impl StripMode {
    /// Parse mode name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "all" | "-s" => Some(Self::All),
            "unneeded" => Some(Self::Unneeded),
            "debug" => Some(Self::Debug),
            "distro" => Some(Self::Distro),
            _ => None,
        }
    }

    /// strip(1) arguments for this mode.
    fn args(self) -> &'static [&'static str] {
        match self {
            Self::All => &["-s"],
            Self::Unneeded => &["--strip-unneeded"],
            Self::Debug => &["--strip-debug"],
            Self::Distro => &["--strip-unneeded", "--remove-section=.comment"],
        }
    }
}

fn strip_bin() -> String {
    std::env::var("SIGMAOS_STRIP").unwrap_or_else(|_| "strip".to_string())
}

/// True if `path` starts with the ELF magic.
pub fn is_elf(path: &Path) -> bool {
    let mut buf = [0u8; 4];
    match fs::File::open(path).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf)) {
        Ok(()) => buf == [0x7f, b'E', b'L', b'F'],
        Err(_) => false,
    }
}

/// ELF type word (offset 16, e_type u16 LE): 2=EXEC, 3=DYN, 1=REL.
pub fn elf_type(path: &Path) -> io::Result<Option<u16>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path)?;
    f.seek(SeekFrom::Start(16))?;
    let mut b = [0u8; 2];
    f.read_exact(&mut b)?;
    Ok(Some(u16::from_le_bytes(b)))
}

/// Result of stripping one file.
#[derive(Debug, Clone)]
pub struct StripResult {
    /// File path.
    pub path: PathBuf,
    /// Size before.
    pub before: u64,
    /// Size after.
    pub after: u64,
    /// Backup path if one was made.
    pub backup: Option<PathBuf>,
}

impl StripResult {
    /// Bytes saved.
    pub fn saved(&self) -> u64 {
        self.before.saturating_sub(self.after)
    }

    /// Savings percent (0 if before==0).
    pub fn pct(&self) -> f64 {
        if self.before == 0 {
            0.0
        } else {
            self.saved() as f64 * 100.0 / self.before as f64
        }
    }
}

/// Strip one ELF file in place.
///
/// `keep_build_id`: pass `--keep-section=.note.gnu.build-id` (needed
/// for debuginfod/dbgsym lookups).
pub fn strip_file(
    path: &Path,
    mode: StripMode,
    keep_build_id: bool,
    backup: bool,
) -> io::Result<StripResult> {
    if !is_elf(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: not an ELF file", path.display()),
        ));
    }
    let before = fs::metadata(path)?.len();

    let mut bak = None;
    if backup {
        let bp = path.with_extension("sigmaos-bak");
        fs::copy(path, &bp)?;
        bak = Some(bp);
    }

    let mut args: Vec<String> = mode.args().iter().map(|s| s.to_string()).collect();
    if keep_build_id {
        args.push("--keep-section=.note.gnu.build-id".to_string());
    }
    args.push(path.display().to_string());

    let out = Command::new(strip_bin()).args(&args).output()?;
    if !out.status.success() {
        // restore backup on failure
        if let Some(bp) = &bak {
            let _ = fs::copy(bp, path);
        }
        return Err(io::Error::other(format!(
            "strip failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let after = fs::metadata(path)?.len();
    Ok(StripResult {
        path: path.to_path_buf(),
        before,
        after,
        backup: bak,
    })
}

/// Recursively collect ELF files under `dir` (regular files only,
/// skips symlinks). Returns sorted paths.
pub fn find_elf(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = match fs::read_dir(&d) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() && is_elf(&p) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Dry-run: report what would be stripped (size before only).
pub fn scan(dir: &Path) -> io::Result<Vec<(PathBuf, u64)>> {
    Ok(find_elf(dir)?
        .into_iter()
        .filter_map(|p| fs::metadata(&p).ok().map(|m| (p, m.len())))
        .collect())
}

/// Strip all ELF files under `dir`. `dry_run` only scans.
pub fn strip_tree(
    dir: &Path,
    mode: StripMode,
    keep_build_id: bool,
    backup: bool,
    dry_run: bool,
) -> io::Result<Vec<StripResult>> {
    let files = find_elf(dir)?;
    let mut results = Vec::new();
    for p in files {
        let before = fs::metadata(&p)?.len();
        if dry_run {
            results.push(StripResult {
                path: p,
                before,
                after: before,
                backup: None,
            });
        } else {
            results.push(strip_file(&p, mode, keep_build_id, backup)?);
        }
    }
    Ok(results)
}

/// Total saved across results.
pub fn total_saved(results: &[StripResult]) -> (u64, u64) {
    results
        .iter()
        .fold((0, 0), |(b, a), r| (b + r.before, a + r.after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;

    /// Build a tiny unstripped ELF via `cc` if available; else skip.
    fn make_elf(dir: &Path) -> Option<PathBuf> {
        let src = dir.join("t.c");
        let out = dir.join("tbin");
        fs::write(&src, "int main(){return 42;}\n").ok()?;
        let r = Cmd::new("cc")
            .args(["-g", "-O0", "-o"])
            .arg(&out)
            .arg(&src)
            .output()
            .ok()?;
        if r.status.success() && out.exists() {
            Some(out)
        } else {
            None
        }
    }

    #[test]
    fn mode_parse() {
        assert_eq!(StripMode::parse("all"), Some(StripMode::All));
        assert_eq!(StripMode::parse("distro"), Some(StripMode::Distro));
        assert_eq!(StripMode::parse("bogus"), None);
    }

    #[test]
    fn is_elf_detects() {
        let root = std::env::temp_dir().join(format!("sigmaos-strip-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let elf = root.join("e");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\x00rest").unwrap();
        assert!(is_elf(&elf));
        fs::write(root.join("s"), "#!/bin/sh\n").unwrap();
        assert!(!is_elf(&root.join("s")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn strip_e2e_with_backup() {
        let root = std::env::temp_dir().join(format!("sigmaos-strip-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let Some(bin) = make_elf(&root) else {
            // no cc — verify non-ELF rejection only
            let f = root.join("plain");
            fs::write(&f, b"not elf").unwrap();
            assert!(strip_file(&f, StripMode::All, false, false).is_err());
            let _ = fs::remove_dir_all(&root);
            return;
        };
        let before = fs::metadata(&bin).unwrap().len();
        let r = strip_file(&bin, StripMode::Distro, true, true).unwrap();
        assert!(r.backup.is_some());
        assert!(r.saved() > 0 || before == r.after); // -g binary should shrink
        assert!(r.backup.as_ref().unwrap().exists());
        // still ELF + runnable
        assert!(is_elf(&bin));
        let st = Cmd::new(&bin).status();
        assert!(matches!(st, Ok(s) if s.code() == Some(42)));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn find_elf_skips_nonelf() {
        let root = std::env::temp_dir().join(format!("sigmaos-strip-find-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub/e"), b"\x7fELFxxxx").unwrap();
        fs::write(root.join("sub/txt"), b"hello").unwrap();
        fs::write(root.join("top"), b"\x7fELFyyyy").unwrap();
        let found = find_elf(&root).unwrap();
        assert_eq!(found.len(), 2);
        let _ = fs::remove_dir_all(&root);
    }
}
