//! Embed source identity while compiling the `orbit` binary.
//!
//! The script lives on the leaf package. A rerun recompiles that binary
//! alone, not `orbit-common` and every crate that depends on it. Identity is
//! decided here, never by reading a run's workspace at execution time.
#![allow(
    clippy::print_stdout,
    reason = "Cargo reads rustc-env and rerun-if-changed instructions only from build script stdout"
)]

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const GIT_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_GIT_OUTPUT_BYTES: u64 = 65_536;

// This build script cannot depend on the crate it is compiling. Keep the
// metadata probe bounded with std alone; failure embeds unknown provenance.
fn git_run(args: &[&str], stdin_bytes: Option<&[u8]>) -> Option<(ExitStatus, String)> {
    let mut child = Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + GIT_TIMEOUT;
    if let Some(bytes) = stdin_bytes {
        let mut stdin = child.stdin.take()?;
        let payload = bytes.to_vec();
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = stdin.write_all(&payload);
            })
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    }
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .spawn(move || {
            let mut buf = Vec::new();
            let result = (&mut stdout)
                .take(MAX_GIT_OUTPUT_BYTES)
                .read_to_end(&mut buf)
                .and_then(|_| std::io::copy(&mut stdout, &mut std::io::sink()))
                .map(|_| buf);
            let _ = tx.send(result);
        })
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() && status.code() != Some(1) {
        return None;
    }
    let buf = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?
        .ok()?;
    let output = String::from_utf8(buf).ok()?;
    Some((status, output))
}

fn git_output(args: &[&str]) -> Option<String> {
    let (status, output) = git_run(args, None)?;
    status.success().then(|| output.trim().to_string())
}

fn watch_existing(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn ignored_top_level_names(entries: &[PathBuf]) -> HashSet<String> {
    let mut stdin = Vec::new();
    for path in entries {
        if let Some(text) = path.to_str() {
            stdin.extend_from_slice(text.as_bytes());
            stdin.push(0);
        }
    }
    if stdin.is_empty() {
        return HashSet::new();
    }
    let Some((status, output)) = git_run(
        &[
            "-c",
            "core.quotepath=false",
            "check-ignore",
            "-z",
            "--stdin",
            "--no-index",
        ],
        Some(&stdin),
    ) else {
        return HashSet::new();
    };
    if !status.success() || output.len() as u64 >= MAX_GIT_OUTPUT_BYTES {
        return HashSet::new();
    }
    output
        .split('\0')
        .filter(|item| !item.is_empty())
        .filter_map(|item| Path::new(item).file_name())
        .filter_map(|name| name.to_str().map(str::to_owned))
        .collect()
}

// Watch every non-ignored top-level workspace entry instead of the workspace
// root itself: Cargo walks rerun-if-changed directories recursively with no
// exclude filter, so watching the root would walk `target/` and `.orbit/` and
// perpetually rerun the build script. Skipping `.git`, `target`, any ancestor
// of `OUT_DIR`, and gitignored top-level entries avoids that churn while
// refreshing dirtiness across tracked edits and nested untracked files.
// Cargo cannot watch the root directory non-recursively, so a brand-new
// untracked entry created directly at the workspace root without touching an
// existing watched path or Git metadata will not trigger a rerun on its own.
fn watch_workspace_entries(workspace: &Path) {
    let out_dir = std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .and_then(|path| std::fs::canonicalize(path).ok());
    let Ok(read_dir) = std::fs::read_dir(workspace) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf)> = read_dir
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name == ".git" || name == "target" || name.contains(['\n', '\r']) {
                return None;
            }
            let path = entry.path();
            if let Some(ref out_dir) = out_dir
                && let Ok(canon) = std::fs::canonicalize(&path)
                && out_dir.starts_with(&canon)
            {
                return None;
            }
            Some((name, path))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let paths: Vec<PathBuf> = entries.iter().map(|(_, path)| path.clone()).collect();
    let ignored = ignored_top_level_names(&paths);
    for (name, path) in entries {
        if !ignored.contains(&name) {
            watch_existing(&path);
        }
    }
}

fn main() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let canonical_workspace = std::fs::canonicalize(&workspace).ok();
    let source_checkout = match (
        git_output(&["rev-parse", "--show-toplevel"])
            .and_then(|path| std::fs::canonicalize(path).ok()),
        canonical_workspace.as_deref(),
    ) {
        (Some(checkout), Some(workspace)) => checkout == workspace,
        _ => false,
    };
    let commit = if source_checkout {
        // Watch both worktree HEAD and the shared branch ref (including packed
        // refs), so a rebuild after checkout or commit cannot reuse stale
        // identity. Cargo treats a missing watched path as always stale, so a
        // path git has not created is never watched: a CI checkout (`git init`,
        // then a fetch by commit) has no packed-refs, and watching it reran
        // this script on every later Cargo command. When the script lived in
        // `orbit-common`, that rebuilt the whole workspace.
        for name in ["HEAD", "index", "packed-refs"] {
            if let Some(path) =
                git_output(&["rev-parse", "--path-format=absolute", "--git-path", name])
            {
                watch_existing(Path::new(&path));
            }
        }
        if let Some(reference) = git_output(&["symbolic-ref", "-q", "HEAD"])
            && let Some(path) = git_output(&[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                &reference,
            ])
        {
            // A packed branch has no loose ref file. Watch the closest existing
            // directory under `refs/` instead, which gains the file on the next
            // commit; packed-refs above covers the packed value.
            let mut path = Path::new(&path);
            while !path.exists()
                && let Some(parent) = path.parent()
                && parent.components().any(|part| part.as_os_str() == "refs")
            {
                path = parent;
            }
            watch_existing(path);
        }
        // Track workspace edits too: a dirty build must never prove fix ancestry.
        if let Some(ref workspace) = canonical_workspace {
            watch_workspace_entries(workspace);
        }
        git_output(&["rev-parse", "--verify", "HEAD"]).unwrap_or_default()
    } else {
        String::new()
    };
    let clean = !commit.is_empty()
        && git_output(&["status", "--porcelain", "--untracked-files=normal"])
            .is_some_and(|status| status.is_empty());
    println!("cargo:rustc-env=ORBIT_BUILD_SOURCE_COMMIT={commit}");
    println!("cargo:rustc-env=ORBIT_BUILD_DIRTY={}", !clean);
}
