//! Chromium's Linux system libraries and fonts.
//!
//! `ldd` names what the headless shell cannot resolve, with the kit's
//! unpacked library directories ahead of the system's. Three ways close the
//! gap: the operator's explicit `--with-deps` runs Playwright's
//! `install-deps` under `sudo`; on Debian or Ubuntu, without root, the
//! packages Playwright lists (and the packages they depend on that the host
//! lacks) are downloaded and unpacked into `root/`; anywhere else the
//! libraries and the command that provides them are reported.

use orbit_common::env_vars;
use orbit_common::fs::io::{atomic_write_text, create_private_dir_all};
use orbit_common::{EnvSnapshot, OrbitError};
use orbit_exec::browser_kit::KitLayout;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::host::{find_on_path, run_interactive, run_probe, run_streaming};
use super::install::LibraryOutcome;

const PROBE_DEADLINE: Duration = Duration::from_secs(60);

/// Packages a server without fonts needs so Chromium does not crash in
/// Skia/FontConfig.
const FONT_PACKAGES: [&str; 3] = ["fontconfig-config", "libfontconfig1", "fonts-dejavu-core"];

const NO_ROOT_TOOLS: [&str; 4] = ["apt-get", "apt-cache", "dpkg-deb", "dpkg-query"];

/// What a missing font is named as in [`LibraryOutcome::unresolved`].
pub(super) const FONT_UNRESOLVED: &str = "fonts: no usable font found";

/// What Playwright's `install-deps --dry-run chromium` names.
#[derive(Debug, Default)]
struct DryRun {
    packages: Vec<String>,
    /// The list is apt's simulated install: every missing package,
    /// dependencies included.
    resolved: bool,
}

/// One archive `apt-get download` would write for a selected package.
struct SelectedArchive {
    package: String,
    /// File name only, as apt prints it: `<package>_<version>_<architecture>.deb`.
    file_name: String,
}

/// Libraries the headless shell at `executable` cannot resolve.
pub(super) fn unresolved(
    layout: &KitLayout,
    executable: &Path,
    env: &EnvSnapshot,
) -> Result<Vec<String>, OrbitError> {
    let mut command = Command::new("ldd");
    command.arg(executable);
    if let Some(path) = library_path(layout, env) {
        command.env(env_vars::LD_LIBRARY_PATH, path);
    }
    let output = run_probe(&mut command, PROBE_DEADLINE)?;
    Ok(parse_not_found(&String::from_utf8_lossy(&output.stdout)))
}

/// The kit's unpacked library directories ahead of the caller's
/// `LD_LIBRARY_PATH`, the way `env.sh` sets it.
fn library_path(layout: &KitLayout, env: &EnvSnapshot) -> Option<String> {
    let mut entries: Vec<String> = layout
        .unpacked_library_dirs()
        .iter()
        .map(|dir| dir.display().to_string())
        .collect();
    if entries.is_empty() {
        return None;
    }
    if let Some(existing) = env
        .ld_library_path()
        .and_then(OsStr::to_str)
        .filter(|value| !value.is_empty())
    {
        entries.push(existing.to_string());
    }
    Some(entries.join(":"))
}

fn parse_not_found(ldd: &str) -> Vec<String> {
    let mut missing: Vec<String> = ldd
        .lines()
        .filter(|line| line.contains("=> not found"))
        .filter_map(|line| line.split_whitespace().next().map(str::to_string))
        .collect();
    missing.sort();
    missing.dedup();
    missing
}

/// `fc-list` is missing or lists no font.
fn fonts_missing(env: &EnvSnapshot) -> bool {
    let Some(fc_list) = find_on_path(env, "fc-list") else {
        return true;
    };
    run_probe(&mut Command::new(fc_list), PROBE_DEADLINE)
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().is_empty())
        .unwrap_or(true)
}

/// Debian, Ubuntu or a derivative, by `/etc/os-release`.
fn debian_like() -> bool {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    release.lines().any(|line| {
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        matches!(key, "ID" | "ID_LIKE")
            && value
                .trim_matches(['"', '\''])
                .split_whitespace()
                .any(|id| id == "debian" || id == "ubuntu")
    })
}

fn no_root_path_available(env: &EnvSnapshot) -> bool {
    debian_like()
        && NO_ROOT_TOOLS
            .iter()
            .all(|tool| find_on_path(env, tool).is_some())
}

/// The command that resolves `unresolved` on this host.
pub(super) fn fix(unresolved: &[String]) -> String {
    if debian_like() {
        "orbit config browser-kit install (unpacks the packages into the kit without root), or \
         orbit config browser-kit install --with-deps (installs them system-wide with sudo)"
            .to_string()
    } else {
        format!(
            "Install the distribution packages that provide {} with the system package manager \
             (for example `dnf provides '*/{}'`), then rerun `orbit config browser-kit install`",
            unresolved.join(", "),
            unresolved.first().map(String::as_str).unwrap_or("libX.so")
        )
    }
}

/// Make every library the headless shell needs resolvable, and give a
/// fontless server fonts.
pub(super) fn resolve(
    layout: &KitLayout,
    node: &Path,
    executable: &Path,
    with_deps: bool,
    env: &EnvSnapshot,
    progress: &mut dyn FnMut(&str),
) -> Result<LibraryOutcome, OrbitError> {
    let missing = unresolved(layout, executable, env)?;
    let fonts_needed = !layout.fonts_conf().is_file() && fonts_missing(env);
    if missing.is_empty() && !fonts_needed {
        return Ok(LibraryOutcome {
            method: "resolved",
            unpacked_packages: Vec::new(),
            unresolved: Vec::new(),
            fix: None,
        });
    }
    let (method, unpacked_packages) = if with_deps {
        progress(
            "Installing Chromium's system libraries with sudo (playwright install-deps chromium)",
        );
        let mut command = Command::new("sudo");
        command
            .arg("--")
            .arg(node)
            .arg(layout.cli_script())
            .args(["install-deps", "chromium"]);
        run_interactive(&mut command, "sudo playwright install-deps chromium")?;
        ("sudo", Vec::new())
    } else if no_root_path_available(env) {
        progress("Unpacking Chromium's missing libraries into the kit (no root needed)");
        (
            "unpacked",
            unpack(layout, node, &missing, fonts_needed, progress)?,
        )
    } else {
        ("unresolved", Vec::new())
    };
    let remaining = unresolved(layout, executable, env)?;
    // Only the no-install-path branch leaves a needed font unprovided: the
    // sudo path installs system fonts and the unpack path writes a fonts
    // config into the kit.
    let fonts_unresolved = fonts_needed && method == "unresolved";
    Ok(library_outcome(
        method,
        unpacked_packages,
        remaining,
        fonts_unresolved,
    ))
}

/// The fix for a font gap left by the no-install-path branch.
fn font_fix() -> String {
    "Install a font package so Chromium has a font to render with (for example \
     fonts-dejavu-core on Debian/Ubuntu, or the distribution package that provides \
     DejaVu Sans), then rerun `orbit config browser-kit install`"
        .to_string()
}

/// Build the outcome, naming a still-missing font as unresolved with its own
/// fix instead of reporting `unresolved` with nothing unresolved.
pub(super) fn library_outcome(
    method: &'static str,
    unpacked_packages: Vec<String>,
    mut unresolved: Vec<String>,
    fonts_unresolved: bool,
) -> LibraryOutcome {
    if fonts_unresolved {
        unresolved.push(FONT_UNRESOLVED.to_string());
    }
    let fix_needed = !unresolved.is_empty();
    let fix = fix_needed.then(|| {
        let libraries: Vec<String> = unresolved
            .iter()
            .filter(|entry| entry.as_str() != FONT_UNRESOLVED)
            .cloned()
            .collect();
        let mut parts = Vec::new();
        if !libraries.is_empty() {
            parts.push(fix(&libraries));
        }
        if fonts_unresolved {
            parts.push(font_fix());
        }
        parts.join(" ")
    });
    LibraryOutcome {
        method: if fix_needed { "unresolved" } else { method },
        unpacked_packages,
        unresolved,
        fix,
    }
}

/// Download the packages that provide what is missing, plus those they
/// depend on that the host lacks, and unpack them into `root/`.
fn unpack(
    layout: &KitLayout,
    node: &Path,
    missing: &[String],
    fonts_needed: bool,
    progress: &mut dyn FnMut(&str),
) -> Result<Vec<String>, OrbitError> {
    let playwright = if missing.is_empty() {
        DryRun::default()
    } else {
        playwright_packages(layout, node)?
    };
    let fonts: Vec<String> = if fonts_needed {
        FONT_PACKAGES
            .iter()
            .map(|name| (*name).to_string())
            .collect()
    } else {
        Vec::new()
    };
    // apt's simulated install already names every missing dependency; a bare
    // package list still needs its dependencies added.
    let mut wanted = if playwright.resolved {
        let mut wanted = playwright.packages;
        wanted.extend(with_dependencies(&fonts)?);
        wanted
    } else {
        with_dependencies(&[playwright.packages, fonts].concat())?
    };
    wanted.sort();
    wanted.dedup();
    let packages = not_installed(&wanted)?;
    let debs = layout.debs();
    let root = layout.unpacked_root();
    for dir in [&debs, &root] {
        create_private_dir_all(dir)
            .map_err(|error| OrbitError::Io(format!("create {}: {error}", dir.display())))?;
    }
    // apt writes `<package>_<version>_<architecture>.deb` (an epoch colon is
    // `%3a` in that name). Extract only the archive `download --print-uris`
    // names for each selected package, including when that exact file is
    // already cached. An older or other-architecture leftover shares the
    // package name and must not be unpacked over the current payload, or
    // abort the install when the leftover itself is corrupt.
    let selected = candidate_archives(&packages)?;
    if !packages.is_empty() {
        download(&packages, &debs, progress)?;
    }
    let mut unpacked = Vec::new();
    for archive in selected {
        let deb = debs.join(&archive.file_name);
        if !deb.is_file() {
            continue;
        }
        let mut command = Command::new("dpkg-deb");
        command.arg("-x").arg(&deb).arg(&root);
        let output = run_probe(&mut command, PROBE_DEADLINE)?;
        if !output.status.success() {
            return Err(OrbitError::Execution(format!(
                "dpkg-deb -x {} failed: {}",
                deb.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        unpacked.push(archive.package);
    }
    if fonts_needed {
        write_fonts_conf(layout)?;
    }
    unpacked.sort();
    unpacked.dedup();
    Ok(unpacked)
}

/// The Debian packages Playwright's `install-deps --dry-run chromium` lists.
/// It exits 1 when packages are missing, so only the listing counts.
fn playwright_packages(layout: &KitLayout, node: &Path) -> Result<DryRun, OrbitError> {
    let mut command = Command::new(node);
    command
        .arg(layout.cli_script())
        .args(["install-deps", "--dry-run", "chromium"]);
    let output = run_probe(&mut command, PROBE_DEADLINE)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let dry_run = parse_dry_run(&stdout);
    if dry_run.packages.is_empty() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(OrbitError::Execution(format!(
            "playwright install-deps --dry-run chromium named no packages for the missing \
             libraries: {}",
            [stdout.trim(), detail.trim()]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    Ok(dry_run)
}

/// Playwright's dry run in either form it has printed: the simulated
/// install (`Missing system dependencies (N):` then one indented package
/// per line), or the command it would run (`sudo -- sh -c "apt-get
/// update&& apt-get install -y --no-install-recommends libasound2t64
/// libnss3"`).
fn parse_dry_run(text: &str) -> DryRun {
    let mut dry_run = DryRun::default();
    let mut listing = false;
    for line in text.lines() {
        if line.starts_with("Missing system dependencies") {
            listing = true;
            dry_run.resolved = true;
            continue;
        }
        let tokens: Vec<&str> = if listing && line.starts_with(char::is_whitespace) {
            line.split_whitespace().collect()
        } else if let Some((_, rest)) = line.split_once("apt-get install") {
            listing = false;
            rest.split_whitespace().collect()
        } else {
            listing = false;
            continue;
        };
        for token in tokens {
            let token = token.trim_matches(['"', '\'']);
            if is_package_name(token) && !dry_run.packages.iter().any(|seen| seen == token) {
                dry_run.packages.push(token.to_string());
            }
        }
    }
    dry_run
}

fn is_package_name(token: &str) -> bool {
    token
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && token.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '+' | '-')
        })
}

/// `packages` and everything they depend on, by `apt-cache depends --recurse`.
fn with_dependencies(packages: &[String]) -> Result<Vec<String>, OrbitError> {
    if packages.is_empty() {
        return Ok(Vec::new());
    }
    let mut command = Command::new("apt-cache");
    command
        .args([
            "depends",
            "--recurse",
            "--no-recommends",
            "--no-suggests",
            "--no-conflicts",
            "--no-breaks",
            "--no-replaces",
            "--no-enhances",
        ])
        .args(packages);
    let output = run_probe(&mut command, Duration::from_secs(180))?;
    let mut all: Vec<String> = packages.to_vec();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        // Unindented lines name packages; indented ones are relations and
        // `<name>` is a virtual package nothing can download.
        let name = line.trim_end();
        if !name.is_empty()
            && !line.starts_with(char::is_whitespace)
            && is_package_name(name)
            && !all.iter().any(|seen| seen == name)
        {
            all.push(name.to_string());
        }
    }
    Ok(all)
}

/// The subset of `packages` dpkg does not report installed.
fn not_installed(packages: &[String]) -> Result<Vec<String>, OrbitError> {
    if packages.is_empty() {
        return Ok(Vec::new());
    }
    let mut command = Command::new("dpkg-query");
    command
        .args(["-W", "-f=${Package} ${db:Status-Abbrev}\\n"])
        .args(packages);
    // Unknown names make dpkg-query exit 1 after listing the known ones.
    let output = run_probe(&mut command, PROBE_DEADLINE)?;
    let listing = String::from_utf8_lossy(&output.stdout);
    let installed: Vec<&str> = listing
        .lines()
        .filter_map(|line| {
            let (name, status) = line.split_once(' ')?;
            status.starts_with("ii").then_some(name)
        })
        .collect();
    Ok(packages
        .iter()
        .filter(|name| !installed.contains(&name.as_str()))
        .cloned()
        .collect())
}

/// `apt-get download` the packages into `debs`, one at a time after a
/// batch failure so one unavailable name does not lose the rest.
fn download(
    packages: &[String],
    debs: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<(), OrbitError> {
    let mut batch = Command::new("apt-get");
    batch.arg("download").args(packages).current_dir(debs);
    if run_streaming(&mut batch, "apt-get download").is_ok() {
        return Ok(());
    }
    let mut failed = Vec::new();
    for package in packages {
        let mut single = Command::new("apt-get");
        single.args(["download", package]).current_dir(debs);
        if run_streaming(&mut single, "apt-get download").is_err() {
            failed.push(package.as_str());
        }
    }
    if !failed.is_empty() {
        progress(&format!(
            "Could not download {}; continuing with the rest",
            failed.join(", ")
        ));
    }
    Ok(())
}

/// The current archive for each package apt can resolve. A name it cannot
/// resolve is omitted so a stale cache entry is not unpacked in its place.
fn candidate_archives(packages: &[String]) -> Result<Vec<SelectedArchive>, OrbitError> {
    if packages.is_empty() {
        return Ok(Vec::new());
    }
    let mut selected = archives_named_in(&print_uris(packages)?, packages);
    if selected.len() == packages.len() {
        return Ok(selected);
    }
    let resolved: Vec<String> = selected
        .iter()
        .map(|archive| archive.package.clone())
        .collect();
    for package in packages {
        if resolved.iter().any(|name| name == package) {
            continue;
        }
        if let Some(archive) = archives_named_in(
            &print_uris(std::slice::from_ref(package))?,
            std::slice::from_ref(package),
        )
        .into_iter()
        .next()
        {
            selected.push(archive);
        }
    }
    selected.sort_by(|left, right| left.package.cmp(&right.package));
    Ok(selected)
}

/// Stdout of `apt-get download --print-uris`. A non-zero status still returns
/// the lines apt printed: one unknown name fails the batch after listing the
/// archives it would write for the rest.
fn print_uris(packages: &[String]) -> Result<String, OrbitError> {
    let mut command = Command::new("apt-get");
    command.arg("download").arg("--print-uris").args(packages);
    let output = run_probe(&mut command, PROBE_DEADLINE)?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn archives_named_in(stdout: &str, packages: &[String]) -> Vec<SelectedArchive> {
    let mut selected = Vec::new();
    for package in packages {
        let Some(file_name) = stdout
            .lines()
            .find_map(|line| filename_for_package(line, package))
        else {
            continue;
        };
        selected.push(SelectedArchive {
            package: package.clone(),
            file_name,
        });
    }
    selected
}

/// `apt-get download --print-uris` prints `'<uri>' <dest> <size> <hash>`.
/// `<dest>` is the file name `apt-get download` writes, not a path.
fn filename_for_package(line: &str, package: &str) -> Option<String> {
    let mut parts = line.split_whitespace();
    let uri = parts.next()?;
    if !(uri.starts_with('\'')
        || uri.starts_with('"')
        || uri.starts_with("http://")
        || uri.starts_with("https://"))
    {
        return None;
    }
    let file_name = parts.next()?.trim_matches(['\'', '"']);
    if archive_matches_package(file_name, package) {
        Some(file_name.to_string())
    } else {
        None
    }
}

/// `<package>_<version>_<architecture>.deb`, with `package` matched whole.
/// Debian package names contain no `_`; the version and architecture are the
/// two remaining fields. The name is one path component, so it cannot escape
/// the cache directory.
fn archive_matches_package(file_name: &str, package: &str) -> bool {
    if !is_package_name(package) {
        return false;
    }
    let Some(rest) = file_name
        .strip_prefix(package)
        .and_then(|rest| rest.strip_prefix('_'))
        .and_then(|rest| rest.strip_suffix(".deb"))
    else {
        return false;
    };
    let Some((version, arch)) = rest.rsplit_once('_') else {
        return false;
    };
    !version.is_empty()
        && !arch.is_empty()
        && !file_name.contains('/')
        && !file_name.contains('\\')
        && Path::new(file_name)
            .file_name()
            .is_some_and(|name| name == file_name)
}

/// The font configuration `env.sh` points `FONTCONFIG_FILE` at.
fn write_fonts_conf(layout: &KitLayout) -> Result<(), OrbitError> {
    let cache = layout.fontconfig_cache();
    create_private_dir_all(&cache)
        .map_err(|error| OrbitError::Io(format!("create {}: {error}", cache.display())))?;
    let root = layout.unpacked_root();
    let conf = format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n\
         <fontconfig>\n  <dir>{}</dir>\n  <cachedir>{}</cachedir>\n  \
         <include ignore_missing=\"yes\">{}</include>\n</fontconfig>\n",
        root.join("usr/share/fonts").display(),
        cache.display(),
        root.join("etc/fonts/conf.d").display(),
    );
    atomic_write_text(&layout.fonts_conf(), &conf).map_err(|error| {
        OrbitError::Io(format!("write {}: {error}", layout.fonts_conf().display()))
    })
}
