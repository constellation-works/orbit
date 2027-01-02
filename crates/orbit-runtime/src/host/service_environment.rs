//! Names-only checks of the managed launcher's actual environment. A login
//! shell is not evidence about a service that was started earlier.

use orbit_common::Env;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use orbit_common::process::output_capture::OUTPUT_TRUNCATED_MARKER;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use orbit_common::process::run_bounded_capped;
use orbit_common::security::child_env::crew_env_file_problem;
use orbit_types::identity::{CrewEnvSource, CrewEnvVar};
use std::collections::BTreeSet;
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::io::Read;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::path::PathBuf;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::Command;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::time::Duration;

/// Maximum bytes read from a systemd `EnvironmentFile=` when checking names. A
/// longer file is not judged.
#[cfg(target_os = "linux")]
const MAX_SYSTEMD_ENV_FILE_BYTES: u64 = 64 * 1024;

#[cfg(test)]
type LaunchdReply = std::cell::RefCell<Option<Vec<u8>>>;

/// What a crew-source diagnosis could and could not establish. A name in
/// `unverified` is evidence about nothing: the evaluating process cannot see
/// the environment the drain will launch from. Names and status only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CrewSourceWarnings {
    /// Sources verified absent for the environment they were checked in: the
    /// evaluating shell when it can see its launch scope, a managed service's
    /// own environment, or an unusable `file:` source.
    pub verified: Vec<String>,
    /// Sources this process could not check: a sandbox hides its launch
    /// scope, or a service's live environment or `clock.env` is unreadable.
    pub unverified: Vec<String>,
}

impl CrewSourceWarnings {
    /// Whether nothing was found wrong or unverifiable.
    pub fn is_empty(&self) -> bool {
        self.verified.is_empty() && self.unverified.is_empty()
    }

    /// Every message, verified first, for a surface that does not distinguish.
    pub fn into_messages(self) -> Vec<String> {
        let mut all = self.verified;
        all.extend(self.unverified);
        all
    }
}

/// Observed launch environment of the clock sweep service (names only, never values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLaunchEnv {
    /// Where the environment came from: `"systemd_live"`, `"systemd_manager"`,
    /// `"launchd"`, `"hidden"`, or `"unavailable"`.
    pub source: &'static str,
    /// True when the service's launch environment could be inspected.
    pub observed: bool,
    /// Variable names with non-empty values in the service's launch context.
    /// Never holds secret values.
    pub held_names: BTreeSet<String>,
    /// Short non-secret explanation when `observed` is false.
    pub note: Option<String>,
}

impl ServiceLaunchEnv {
    fn unavailable(note: impl Into<String>) -> Self {
        Self {
            source: "unavailable",
            observed: false,
            held_names: BTreeSet::new(),
            note: Some(note.into()),
        }
    }
}

/// Observe the variable names present (with non-empty values) in the clock
/// sweep service's actual launch context. Never inspects the calling shell's
/// interactive environment and never returns secret values.
pub fn observe_clock_service_launch_env(global_root: &Path, env: &Env) -> ServiceLaunchEnv {
    if evaluating_scope_hidden(global_root) {
        return ServiceLaunchEnv {
            source: "hidden",
            observed: false,
            held_names: BTreeSet::new(),
            note: Some("sandbox hides the host launch environment".to_string()),
        };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = env;
    #[cfg(target_os = "linux")]
    {
        let Some(home) = env.home().map(PathBuf::from) else {
            return ServiceLaunchEnv::unavailable(
                "HOME is unset; cannot locate orbit-sweep.service",
            );
        };
        let Some(path) = find_systemd_user_unit(&home, "orbit-sweep.service") else {
            return ServiceLaunchEnv::unavailable("orbit-sweep.service unit file not found");
        };
        if let Some(held_names) = linux_service_names("orbit-sweep.service", &path) {
            return ServiceLaunchEnv {
                source: "systemd_live",
                observed: true,
                held_names,
                note: None,
            };
        }
        linux_service_launch_env("orbit-sweep.service", &path)
    }
    #[cfg(target_os = "macos")]
    {
        match launchd_service_names("com.orbit.sweep") {
            Some(held_names) => ServiceLaunchEnv {
                source: "launchd",
                observed: true,
                held_names,
                note: None,
            },
            None => ServiceLaunchEnv::unavailable(
                "launchd environment for com.orbit.sweep could not be inspected",
            ),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        ServiceLaunchEnv::unavailable(
            "service launch environment inspection is unsupported on this OS",
        )
    }
}

#[cfg(target_os = "linux")]
fn find_systemd_user_unit(home: &Path, unit: &str) -> Option<PathBuf> {
    [
        home.join(".config/systemd/user"),
        home.join(".local/share/systemd/user"),
        PathBuf::from("/etc/systemd/user"),
        PathBuf::from("/usr/local/lib/systemd/user"),
        PathBuf::from("/usr/lib/systemd/user"),
    ]
    .into_iter()
    .map(|directory| directory.join(unit))
    .find(|path| path.is_file())
}

/// Inspect the actual launch environment of an idle oneshot systemd user unit:
/// `systemctl --user show-environment` overlaid with the unit's own environment
/// directives after verifying canonical `FragmentPath`. Values are discarded
/// immediately; only variable names survive.
#[cfg(target_os = "linux")]
fn linux_service_launch_env(unit: &str, expected_path: &Path) -> ServiceLaunchEnv {
    let mut manager_env_cmd = Command::new("systemctl");
    manager_env_cmd.args(["--user", "show-environment"]);
    let Ok(manager_out) =
        run_bounded_capped(&mut manager_env_cmd, Duration::from_secs(2), 256 * 1024)
    else {
        return ServiceLaunchEnv::unavailable("cannot run `systemctl --user show-environment`");
    };
    if !manager_out.status.success() {
        return ServiceLaunchEnv::unavailable(
            "`systemctl --user show-environment` failed (user manager unavailable)",
        );
    }
    let Some(mut held_names) = parse_systemd_env_lines(&manager_out.stdout) else {
        return ServiceLaunchEnv::unavailable(
            "`systemctl --user show-environment` output was truncated or unreadable",
        );
    };

    let mut unit_cmd = Command::new("systemctl");
    unit_cmd.args([
        "--user",
        "show",
        "--property=FragmentPath",
        "--property=PassEnvironment",
        "--property=Environment",
        "--property=EnvironmentFiles",
        "--property=UnsetEnvironment",
        unit,
    ]);
    let Ok(unit_out) = run_bounded_capped(&mut unit_cmd, Duration::from_secs(2), 64 * 1024) else {
        return ServiceLaunchEnv::unavailable(format!("cannot inspect `{unit}` properties"));
    };
    if !unit_out.status.success() || unit_out.stdout.ends_with(OUTPUT_TRUNCATED_MARKER) {
        return ServiceLaunchEnv::unavailable(format!(
            "`systemctl --user show {unit}` failed or was truncated"
        ));
    }
    let Ok(text) = std::str::from_utf8(&unit_out.stdout) else {
        return ServiceLaunchEnv::unavailable(format!("`{unit}` properties were not valid UTF-8"));
    };
    let fragment = text
        .lines()
        .find_map(|line| line.strip_prefix("FragmentPath="));
    let Some(fragment) = fragment else {
        return ServiceLaunchEnv::unavailable(format!("`{unit}` reported no FragmentPath"));
    };
    let (Ok(actual), Ok(expected)) = (
        std::fs::canonicalize(fragment),
        std::fs::canonicalize(expected_path),
    ) else {
        return ServiceLaunchEnv::unavailable(format!("cannot verify `{unit}` FragmentPath"));
    };
    if actual != expected {
        return ServiceLaunchEnv::unavailable(format!(
            "`{unit}` FragmentPath does not match the installed user unit"
        ));
    }

    if let Err(reason) = overlay_systemd_unit_environment(&mut held_names, text) {
        return ServiceLaunchEnv::unavailable(format!("`{unit}` {reason}"));
    }

    ServiceLaunchEnv {
        source: "systemd_manager",
        observed: true,
        held_names,
        note: None,
    }
}

/// Apply a unit's environment directives, as `systemctl show` prints them, to
/// the manager's `held` names in systemd's own order: `Environment=`, then each
/// `EnvironmentFile=`, then `UnsetEnvironment=`. An error names what makes the
/// effective environment unknowable, never a value.
#[cfg(target_os = "linux")]
fn overlay_systemd_unit_environment(
    held: &mut BTreeSet<String>,
    properties: &str,
) -> Result<(), &'static str> {
    // One line per property, except `EnvironmentFiles=`: one line per file.
    let values = |key: &'static str| {
        properties
            .lines()
            .filter_map(move |line| line.strip_prefix(key)?.strip_prefix('='))
            .filter(|value| !value.trim().is_empty())
    };
    // These come from the manager's process, which `show-environment` does not
    // describe.
    if values("PassEnvironment").next().is_some() {
        return Err("sets PassEnvironment, whose source cannot be inspected");
    }
    for property in values("Environment") {
        for word in systemd_words(property).ok_or("has an unreadable Environment")? {
            if let Some((name, value)) = word.split_once('=') {
                set_held(held, name, !value.is_empty());
            }
        }
    }
    for property in values("EnvironmentFiles") {
        let files = parse_systemd_environment_files(property)
            .ok_or("has an EnvironmentFile entry that cannot be parsed")?;
        for (path, ignore_errors) in files {
            if let Some(contents) = read_systemd_env_file(&path, ignore_errors)? {
                apply_systemd_env_file_names(held, &contents)
                    .ok_or("has an EnvironmentFile whose lines cannot be told apart")?;
            }
        }
    }
    for property in values("UnsetEnvironment") {
        for word in systemd_words(property).ok_or("has an unreadable UnsetEnvironment")? {
            match word.split_once('=') {
                None => {
                    held.remove(&word);
                }
                // Removed only when the value matches, and values are not kept.
                Some((name, _)) if held.contains(name) => {
                    return Err("unsets a variable only for one value, which is not compared");
                }
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// The contents of one `EnvironmentFile=`, or `None` for a missing optional one.
#[cfg(target_os = "linux")]
fn read_systemd_env_file(path: &str, ignore_errors: bool) -> Result<Option<String>, &'static str> {
    if path.contains(['*', '?', '[']) {
        return Err("has an EnvironmentFile pattern, which is not expanded");
    }
    let file = match orbit_common::fs::io::open_read_only_no_follow(Path::new(path)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && ignore_errors => {
            return Ok(None);
        }
        Err(_) => return Err("has an EnvironmentFile that cannot be opened"),
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err("has an EnvironmentFile that is not a regular file");
    }
    let mut contents = String::new();
    file.take(MAX_SYSTEMD_ENV_FILE_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(|_| "has an EnvironmentFile that cannot be read")?;
    if contents.len() as u64 > MAX_SYSTEMD_ENV_FILE_BYTES {
        return Err("has an EnvironmentFile that is too large to inspect");
    }
    Ok(Some(contents))
}

/// Record whether `name` ends up with a non-empty value.
#[cfg(target_os = "linux")]
fn set_held(held: &mut BTreeSet<String>, name: &str, set: bool) {
    if name.is_empty() {
        return;
    }
    if set {
        held.insert(name.to_string());
    } else {
        held.remove(name);
    }
}

/// Parse `NAME=VALUE` lines from `systemctl --user show-environment`, keeping
/// only variable names whose value is non-empty. Returns `None` on truncation
/// or invalid UTF-8.
#[cfg(target_os = "linux")]
fn parse_systemd_env_lines(stdout: &[u8]) -> Option<BTreeSet<String>> {
    if stdout.ends_with(OUTPUT_TRUNCATED_MARKER) {
        return None;
    }
    let text = std::str::from_utf8(stdout).ok()?;
    let mut held = BTreeSet::new();
    for line in text.lines() {
        if let Some((name, value)) = line.split_once('=') {
            set_held(&mut held, name, !value.is_empty());
        }
    }
    Some(held)
}

/// Parse systemd's `EnvironmentFiles=` show property into `(path, ignore_errors)`
/// entries. Returns `None` if an entry cannot be parsed unambiguously.
#[cfg(target_os = "linux")]
fn parse_systemd_environment_files(property: &str) -> Option<Vec<(String, bool)>> {
    let mut rest = property.trim();
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (path, after) = rest.split_once(" (ignore_errors=")?;
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        let (flag, next) = after.split_once(')')?;
        let ignore_errors = match flag {
            "yes" => true,
            "no" => false,
            _ => return None,
        };
        out.push((path.to_string(), ignore_errors));
        rest = next.trim_start();
    }
    Some(out)
}

/// Overlay `NAME=VALUE` lines from a systemd `EnvironmentFile=` onto `held`,
/// keeping only variable names and discarding all values immediately. `None`
/// when a value continues on the next line, which would hide or invent names.
#[cfg(target_os = "linux")]
fn apply_systemd_env_file_names(held: &mut BTreeSet<String>, text: &str) -> Option<()> {
    for line in text.lines() {
        let line = line.trim();
        if line.ends_with('\\') {
            return None;
        }
        if line.starts_with(['#', ';']) {
            continue;
        }
        if let Some((name, value)) = line.split_once('=') {
            set_held(held, name.trim(), systemd_value_is_set(value.trim())?);
        }
    }
    Some(())
}

/// Whether an `EnvironmentFile=` value is non-empty. Quoted parts at its start
/// are joined, so `""` sets nothing. `None` when a quote stays open.
#[cfg(target_os = "linux")]
fn systemd_value_is_set(mut value: &str) -> Option<bool> {
    let mut set = false;
    while let Some(quote @ ('"' | '\'')) = value.chars().next() {
        let quoted = &value[1..];
        let mut escaped = false;
        let close = quoted.find(|ch| {
            let closes = ch == quote && !escaped;
            escaped = ch == '\\' && !escaped;
            closes
        })?;
        set |= close > 0;
        value = quoted[close + 1..].trim_start();
    }
    Some(set || !value.is_empty())
}

/// Split a `systemctl show` list property into its words. A word may be
/// double-quoted with `\"` and `\\` escapes. `None` when a quote stays open.
#[cfg(target_os = "linux")]
fn systemd_words(property: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = None::<String>;
    let mut in_quotes = false;
    let mut chars = property.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                word.get_or_insert_default();
            }
            '\\' if in_quotes => word.get_or_insert_default().push(chars.next()?),
            ch if ch.is_whitespace() && !in_quotes => words.extend(word.take()),
            ch => word.get_or_insert_default().push(ch),
        }
    }
    words.extend(word);
    (!in_quotes).then_some(words)
}

/// Whether this process runs inside an agent sandbox that hides the host's
/// launch scope (service environments, `clock.env`) from it, so an unset
/// variable here says nothing about what a drain launches with.
pub fn evaluating_scope_hidden(global_root: &Path) -> bool {
    super::plugin::sandbox_mask::plugin_trees_masked(global_root)
        || super::plugin::sandbox_mask::decision_channel_store_masked(global_root)
}

/// Diagnose a successful `crews.<crew>.env` write against the host's global
/// Orbit root, without holding a runtime handle.
pub fn crew_env_config_write_warnings_for_root(
    global_root: &Path,
    key: &str,
    value: &serde_json::Value,
    env: &Env,
) -> Vec<String> {
    let Some(name) = key
        .strip_prefix("crews.")
        .and_then(|key| key.strip_suffix(".env"))
    else {
        return Vec::new();
    };
    let entries = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter_map(|entry| CrewEnvVar::parse(entry).ok())
        .collect();
    crew_source_environment_warnings(global_root, &[(name.to_string(), entries)], env)
        .into_messages()
}

/// Warnings for declared crew sources missing from the current shell or a
/// managed service. Probe failures are reported as unverified, never as
/// success and never as absence. A `file:` source is read by the host itself
/// whatever launches it, so it is reported by the file's own state and no
/// launcher is asked about it.
///
/// A variable missing from a sandboxed evaluating process is unverified: the
/// sandbox hides the launch scope, so the miss is evidence about this process
/// only.
pub fn crew_source_environment_warnings(
    global_root: &Path,
    crews: &[(String, Vec<CrewEnvVar>)],
    env: &Env,
) -> CrewSourceWarnings {
    if crews.iter().all(|(_, entries)| entries.is_empty()) {
        return CrewSourceWarnings::default();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = global_root;
    let hidden = evaluating_scope_hidden(global_root);
    let mut warnings = CrewSourceWarnings::default();
    for (crew, entries) in crews {
        for entry in entries {
            match &entry.source {
                CrewEnvSource::Variable(source) => {
                    if env.var(source).is_none_or(OsStr::is_empty) {
                        if hidden {
                            warnings.unverified.push(format!(
                                "crew `{crew}` env source {source} is absent from this sandboxed \
                                 process; its launch environment is not visible from here"
                            ));
                        } else {
                            warnings.verified.push(format!(
                                "crew `{crew}` env source {source} is unset or empty in the \
                                 current shell"
                            ));
                        }
                    }
                }
                CrewEnvSource::File(_) => {
                    if let Some(problem) = crew_env_file_problem(env, entry) {
                        warnings.verified.push(format!(
                            "crew `{crew}` env source {} (for {}) is unusable: {problem}; the \
                             crew is unavailable until the file is fixed",
                            entry.source, entry.name
                        ));
                    }
                }
            }
        }
    }
    if source_names(crews).is_empty() {
        return warnings;
    }
    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    let Some(home) = env.home().map(PathBuf::from) else {
        return warnings;
    };
    #[cfg(test)]
    if let Some(reply) = LAUNCHD_TEST_REPLY.with_borrow(Clone::clone) {
        report_launchd_services(global_root, &home, crews, &mut warnings, |_| {
            parse_launchd_service_names(&reply)
        });
        return warnings;
    }
    #[cfg(target_os = "linux")]
    for unit in ["orbit-web.service", "orbit-sweep.service"] {
        let Some(path) = find_systemd_user_unit(&home, unit) else {
            continue;
        };
        let location = format!(
            "{unit} (systemd user manager, {} and its Environment=/EnvironmentFile= drop-ins)",
            path.display()
        );
        let sources = source_names(crews);
        let (held, clock_readable) = service_source_names(
            global_root,
            crews,
            &sources,
            &mut warnings,
            unit == "orbit-sweep.service",
            || linux_service_names(unit, &path),
        );
        report_service(
            &mut warnings,
            crews,
            held,
            clock_readable,
            |crew, source| {
                format!(
                    "crew `{crew}` env source {source} is unset or empty in the managed service \
                     environment: {location}; export it in the service environment and restart \
                     the service before starting a new drain"
                )
            },
            format!(
                "cannot verify crew env sources {} in the managed service environment: \
                 {location}; service is stopped or its live environment is unreadable; a login \
                 shell export does not supply a service",
                sources.join(", ")
            ),
        );
    }
    #[cfg(target_os = "macos")]
    report_launchd_services(
        global_root,
        &home,
        crews,
        &mut warnings,
        launchd_service_names,
    );
    warnings
}

#[cfg(any(target_os = "macos", test))]
fn report_launchd_services(
    global_root: &Path,
    home: &Path,
    crews: &[(String, Vec<CrewEnvVar>)],
    warnings: &mut CrewSourceWarnings,
    observe: impl Fn(&str) -> Option<BTreeSet<String>>,
) {
    for label in ["com.orbit.web", "com.orbit.sweep"] {
        let path = home
            .join("Library/LaunchAgents")
            .join(format!("{label}.plist"));
        if !path.is_file() {
            continue;
        }
        let sources = source_names(crews);
        let (held, clock_readable) = service_source_names(
            global_root,
            crews,
            &sources,
            warnings,
            label == "com.orbit.sweep",
            || observe(label),
        );
        let root = global_root.display();
        report_service(
            warnings,
            crews,
            held,
            clock_readable,
            |crew, source| {
                format!(
                    "crew `{crew}` env source {source} is unset or empty in the managed service \
                     environment: {label} (launchd, {} EnvironmentVariables; clock runs also \
                     read {root}/clock.env); provide the source there and reload the LaunchAgent \
                     before starting a new drain",
                    path.display()
                )
            },
            format!(
                "cannot verify crew env sources {} in {label}'s managed launchd environment ({} \
                 EnvironmentVariables; clock runs also read {root}/clock.env); a login shell \
                 export does not supply a LaunchAgent",
                sources.join(", "),
                path.display()
            ),
        );
    }
}

/// Combine clock evidence with the live service environment when available.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn service_source_names(
    global_root: &Path,
    crews: &[(String, Vec<CrewEnvVar>)],
    sources: &[String],
    warnings: &mut CrewSourceWarnings,
    uses_clock: bool,
    observe: impl FnOnce() -> Option<BTreeSet<String>>,
) -> (Option<BTreeSet<String>>, bool) {
    let (clock, clock_readable) = if uses_clock {
        clock_source_names(global_root, crews, warnings)
    } else {
        (BTreeSet::new(), true)
    };
    let held = if sources.iter().all(|source| clock.contains(source)) {
        Some(clock)
    } else {
        observe().map(|mut held| {
            held.extend(clock);
            held
        })
    };
    (held, clock_readable)
}

/// Sort one managed service's findings: a source its environment lacks is
/// verified absent, unless an unreadable `clock.env` may hold it; a service
/// that could not be read leaves every source unverified.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn report_service(
    warnings: &mut CrewSourceWarnings,
    crews: &[(String, Vec<CrewEnvVar>)],
    held: Option<BTreeSet<String>>,
    clock_readable: bool,
    missing: impl Fn(&str, &str) -> String,
    unreadable: String,
) {
    let Some(held) = held else {
        warnings.unverified.push(unreadable);
        return;
    };
    for (crew, entries) in crews {
        for source in entries.iter().filter_map(|entry| entry.source.variable()) {
            if held.contains(source) {
                continue;
            }
            let message = missing(crew, source);
            if clock_readable {
                warnings.verified.push(message);
            } else {
                warnings
                    .unverified
                    .push(message.replace("is unset or empty in", "is not held by"));
            }
        }
    }
}

/// The source variables the crews read, which a launcher's environment must
/// supply; `file:` sources need nothing from a launcher.
fn source_names(crews: &[(String, Vec<CrewEnvVar>)]) -> Vec<String> {
    crews
        .iter()
        .flat_map(|(_, entries)| entries.iter().filter_map(|entry| entry.source.variable()))
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(target_os = "linux")]
fn linux_service_names(unit: &str, path: &Path) -> Option<BTreeSet<String>> {
    let mut command = Command::new("systemctl");
    command.args([
        "--user",
        "show",
        "--property=MainPID",
        "--property=FragmentPath",
        unit,
    ]);
    let output = run_bounded_capped(&mut command, Duration::from_secs(2), 8192).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    // Do not mistake another user's manager or an overridden unit for the
    // installed launcher we are checking.
    let fragment = text
        .lines()
        .find_map(|line| line.strip_prefix("FragmentPath="))?;
    if std::fs::canonicalize(fragment).ok()? != std::fs::canonicalize(path).ok()? {
        return None;
    }
    let pid = text
        .lines()
        .find_map(|line| line.strip_prefix("MainPID="))?
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0)?;
    let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    Some(
        bytes
            .split(|byte| *byte == 0)
            .filter_map(|entry| {
                let split = entry.iter().position(|byte| *byte == b'=')?;
                (split + 1 < entry.len())
                    .then(|| {
                        std::str::from_utf8(&entry[..split])
                            .ok()
                            .map(str::to_string)
                    })
                    .flatten()
            })
            .collect(),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn clock_source_names(
    global_root: &Path,
    crews: &[(String, Vec<CrewEnvVar>)],
    warnings: &mut CrewSourceWarnings,
) -> (BTreeSet<String>, bool) {
    match orbit_common::security::operator_env::clock_env_file_names(
        global_root,
        &source_names(crews),
    ) {
        Ok(names) => (names.unwrap_or_default().into_iter().collect(), true),
        Err(_) => {
            warnings.unverified.push(format!(
                "cannot verify crew sources in {}/clock.env: the file is unreadable or fails \
                 owner-only checks; run `orbit doctor` for clock environment diagnostics",
                global_root.display()
            ));
            (BTreeSet::new(), false)
        }
    }
}

#[cfg(target_os = "macos")]
fn launchd_service_names(label: &str) -> Option<BTreeSet<String>> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let mut command = Command::new("launchctl");
    command.args(["print", &format!("gui/{uid}/{label}")]);
    let output = run_bounded_capped(&mut command, Duration::from_secs(2), 256 * 1024).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_launchd_service_names(&output.stdout)
}

#[cfg(any(target_os = "macos", test))]
fn parse_launchd_service_names(stdout: &[u8]) -> Option<BTreeSet<String>> {
    if stdout.ends_with(OUTPUT_TRUNCATED_MARKER) {
        return None;
    }
    let text = std::str::from_utf8(stdout).ok()?;
    let mut blocks = std::collections::BTreeMap::<String, Vec<(String, bool)>>::new();
    let mut block = None;
    for line in text.lines().map(str::trim) {
        if [
            "default environment = {",
            "inherited environment = {",
            "environment = {",
        ]
        .contains(&line)
        {
            block = Some(line.to_string());
        } else if line == "}" {
            block = None;
        } else if let Some(block) = &block
            && let Some((name, value)) = line.split_once(" => ")
        {
            blocks
                .entry(block.clone())
                .or_default()
                .push((name.to_string(), !value.trim_matches('"').is_empty()));
        }
    }
    if blocks.is_empty() {
        return None;
    }
    let mut held = BTreeSet::new();
    for key in [
        "default environment = {",
        "inherited environment = {",
        "environment = {",
    ] {
        for (name, nonempty) in blocks.get(key).into_iter().flatten() {
            if *nonempty {
                held.insert(name.clone());
            } else {
                held.remove(name);
            }
        }
    }
    Some(held)
}

#[cfg(test)]
thread_local! {
    pub(super) static LAUNCHD_TEST_REPLY: LaunchdReply = const { std::cell::RefCell::new(None) };
}
