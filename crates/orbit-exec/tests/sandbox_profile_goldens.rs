//! Goldens of the compiled sandbox for representative activity policies.
//!
//! Each case is a resolved filesystem profile shaped like the one the
//! runtime hands the spawn path, compiled through this crate's public
//! entry points exactly as the spawn path compiles it:
//!
//! - `macos/<case>.sbpl`: [`compile_macos_sandbox_profile`] followed by the
//!   agent mask ([`append_macos_subpath_mask`] over the plugin trees,
//!   [`append_macos_file_mask`] over `clock.env`) or, for a plugin backend, the
//!   read boundary and network clause. The SBPL compiler is plain text
//!   generation, so these goldens are checked on every platform.
//! - `linux/<case>.txt` (Linux only, because the credential masks read the
//!   host mount table): the Bubblewrap argv with the varying host root
//!   entries elided by the test-support renderer, based on
//!   [`orbit_exec::compile_linux_bwrap_golden_argv`], or the Landlock grants a
//!   plugin backend is confined by.
//!
//! The cases: a leaf worker writing its managed worktree, a write deny nested
//! below a re-allow, a reviewer with no source writes, a plugin backend, the
//! provider credential carve-out, and a global runtime store redirected by a
//! symlink. A redirected store compiles to its target on both platforms: that
//! is why the runtime resolver must drop one before compiling.
//!
//! More cases render the install-time plugin build profile, one per phase
//! (`plugin_build_fetch`, `plugin_build_offline`), through
//! [`orbit_exec::compile_linux_build_argv`]; the rendering elides the host's
//! system runtime binds, which vary by distribution. macOS runs no `fetch`
//! phase, so [`orbit_exec::compile_macos_build_profile`] renders only
//! `plugin_build_offline`. The macOS script-step profile renders through
//! [`orbit_exec::compile_macos_script_profile`] for a run worktree
//! (`script_worktree`) and a read-only workspace root
//! (`script_read_only_root`).
//!
//! The fixture renders in a child of this binary with a cleared environment
//! and a fixture `HOME`, so provider and Cargo overrides on the host cannot
//! leak into the output. Fixture paths render as `<ROOT>`.
//!
//! This stays its own binary. The golden gate selects
//! `--test sandbox_profile_goldens`, so it does not link the sandbox
//! enforcement suite.
//!
//! Regenerate with `make goldens UPDATE=1` (or
//! `ORBIT_UPDATE_SANDBOX_GOLDENS=1 cargo test -p orbit-exec -p orbit-cli --test
//! sandbox_profile_goldens`) and explain every diff in the PR: a policy
//! change is meant to arrive as a reviewed golden diff.

#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::print_stderr, clippy::unwrap_used)]
#![cfg(unix)]

use orbit_exec::{
    BuildPhaseNetwork, BuildSandboxSpec, MacosNetworkAccess, append_macos_file_mask,
    append_macos_network_access, append_macos_read_boundary, append_macos_subpath_mask,
    compile_macos_sandbox_profile,
};
use orbit_types::policy::ResolvedFsProfile;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const UPDATE_ENV: &str = "ORBIT_UPDATE_SANDBOX_GOLDENS";

/// Set on the child only: where it writes the rendered cases.
const OUTPUT_ENV: &str = "ORBIT_TEST_SANDBOX_GOLDEN_OUTPUT";

/// Set on the child only: the fixture root, which is also its `HOME` parent.
const ROOT_ENV: &str = "ORBIT_TEST_SANDBOX_GOLDEN_ROOT";

const CHILD_TEST: &str = "render_compiled_profiles_in_a_pinned_environment";

const CHILD_DEADLINE: Duration = orbit_common::test_env::CHILD_TEST_DEADLINE;

/// The macOS script profile (`docs/design/script-steps/2_design.md` §3), for a
/// run worktree cwd and for the workspace root read-only.
const SCRIPT_CASES: [(&str, bool); 2] =
    [("script_worktree", true), ("script_read_only_root", false)];

/// The Linux install-time plugin build profile, one case per phase
/// (`docs/design/plugins/specs/install-time-build.md` §3.2–§3.3).
#[cfg(target_os = "linux")]
const BUILD_CASES: [(&str, BuildPhaseNetwork); 2] = [
    ("plugin_build_fetch", BuildPhaseNetwork::Https),
    ("plugin_build_offline", BuildPhaseNetwork::None),
];

/// One activity policy and the provider whose CLI it confines.
struct Case {
    name: &'static str,
    provider: &'static str,
    profile: ResolvedFsProfile,
    /// The directory the child starts in.
    #[cfg(target_os = "linux")]
    cwd: PathBuf,
    #[cfg(target_os = "linux")]
    managed_worktree: bool,
    kind: CaseKind,
}

enum CaseKind {
    /// An agent CLI: the plugin mask is appended last.
    Agent,
    /// The same profile compiled for two providers, to show the credential
    /// carve-out one of them gets.
    ProviderPair(&'static str),
    /// A plugin backend: read boundary and no network.
    PluginBackend,
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    global: PathBuf,
    repo: PathBuf,
    worktree: PathBuf,
    inspection: PathBuf,
    redirected_global: PathBuf,
    plugin_root: PathBuf,
    plugin_state: PathBuf,
    build_dir: PathBuf,
    build_readable: Vec<PathBuf>,
    script_worktree: PathBuf,
    script_scratch: PathBuf,
    script_readable: Vec<PathBuf>,
    script_writable: Vec<PathBuf>,
}

impl Fixture {
    fn create(root: &Path) -> Self {
        let root = root.canonicalize().expect("canonical root");
        let home = root.join("home");
        let global = home.join(".orbit");
        let repo = root.join("repo");
        let worktree = repo.join(".orbit/state/worktrees/orbit-jrun-golden");
        let inspection = root.join("inspection");
        let redirected_global = root.join("redirected/.orbit");
        let plugin_root = global.join("plugins/demo");
        let plugin_state = global.join("state/plugins/demo");
        let build_dir = global.join("plugins/demo/.build-golden");
        let toolchain = home.join(".rustup/toolchains/stable-golden");
        let build_readable = vec![
            home.join(".cargo/bin/cargo"),
            toolchain.clone(),
            home.join(".rustup/settings.toml"),
        ];
        // The script case has its own linked worktree: a Git pointer in the
        // leaf worker's worktree would add its gitdir binds to the Linux
        // goldens.
        let script_worktree = repo.join(".orbit/state/worktrees/orbit-jrun-script");
        let script_scratch = repo.join(".orbit/state/scripts/runs/run-golden/render-00000000");
        // A fixture interpreter, not `/bin/sh`: the compiler canonicalizes
        // recorded interpreters, and `/bin/sh` resolves differently per host
        // (`/usr/bin/dash` on Debian-family Linux).
        let script_readable = vec![
            root.join("tools/sh"),
            root.join("library"),
            global.join("bin/orbit"),
        ];
        let script_writable = vec![root.join("outbox")];
        for dir in [
            home.join(".ssh"),
            root.join("runtime"),
            home.join(".aws"),
            home.join(".cargo/registry"),
            home.join(".cargo/git"),
            global.join("state/logs"),
            global.join("state/audit"),
            global.join("state/plugin-secrets"),
            global.join("state/decision-channels"),
            global.join("state/plugin-callbacks"),
            global.join("state/plugin-broker/masked"),
            global.join("plugins/.grants"),
            global.join("tasks"),
            global.join("cache/bin"),
            repo.join(".orbit/auto_tasks"),
            repo.join(".orbit/tmp"),
            repo.join("src"),
            worktree.join("src"),
            worktree.join("src/generated/schema/v1"),
            worktree.join(".orbit/tmp"),
            inspection.join("src"),
            redirected_global.join("state/logs"),
            redirected_global.join("state/audit"),
            redirected_global.join("tasks"),
            root.join("outside"),
            plugin_root.clone(),
            plugin_state.clone(),
            build_dir.join("src"),
            toolchain.join("bin"),
            home.join(".cargo/bin"),
            script_worktree.join("src"),
            repo.join(".git/worktrees/orbit-jrun-script"),
            root.join("tools"),
            root.join("library"),
            root.join("outbox"),
            global.join("bin"),
        ] {
            std::fs::create_dir_all(&dir).expect("fixture dir");
        }
        std::fs::write(home.join(".cargo/credentials.toml"), "").expect("cargo token");
        std::fs::write(global.join("orbit.db"), "").expect("global db");
        std::fs::write(global.join("clock.env"), "").expect("clock credentials");
        std::fs::write(redirected_global.join("orbit.db"), "").expect("redirected db");
        std::fs::write(plugin_root.join("backend.sh"), "#!/bin/sh\n").expect("backend");
        std::fs::write(home.join(".cargo/bin/cargo"), "").expect("cargo proxy");
        std::fs::write(home.join(".rustup/settings.toml"), "").expect("rustup settings");
        std::os::unix::fs::symlink(root.join("outside"), redirected_global.join("cache"))
            .expect("redirect the host cache store");
        std::fs::write(global.join("bin/orbit"), "").expect("orbit binary");
        std::fs::write(root.join("tools/sh"), "").expect("script interpreter");
        std::fs::write(
            script_worktree.join(".git"),
            format!(
                "gitdir: {}/.git/worktrees/orbit-jrun-script\n",
                repo.display()
            ),
        )
        .expect("worktree git pointer");
        std::fs::write(
            repo.join(".git/worktrees/orbit-jrun-script/commondir"),
            "../..\n",
        )
        .expect("worktree commondir");
        for dir in orbit_exec::SCRIPT_SCRATCH_DIRS {
            std::fs::create_dir_all(script_scratch.join(dir)).expect("script scratch");
        }
        Self {
            root,
            home,
            global,
            repo,
            worktree,
            inspection,
            redirected_global,
            plugin_root,
            plugin_state,
            build_dir,
            build_readable,
            script_worktree,
            script_scratch,
            script_readable,
            script_writable,
        }
    }

    /// The one runtime root the resolver grants: the host cache, for an
    /// implementer only, without its program folder. No profile gets an Orbit
    /// store.
    fn host_cache(global: &Path) -> String {
        format!("{}/cache/**", global.display())
    }

    fn build_spec(&self, network: BuildPhaseNetwork) -> BuildSandboxSpec<'_> {
        BuildSandboxSpec {
            build_dir: &self.build_dir,
            readable: &self.build_readable,
            home: Some(self.home.as_os_str()),
            network,
        }
    }

    fn render_script_macos(&self, cwd_writable: bool) -> String {
        let cwd = if cwd_writable {
            &self.script_worktree
        } else {
            &self.repo
        };
        let masked = [
            cwd.join(".orbit"),
            self.global.clone(),
            self.repo.join(".orbit"),
        ];
        let spec = orbit_exec::ScriptSandboxSpec {
            cwd,
            cwd_writable,
            scratch: &self.script_scratch,
            readable: &self.script_readable,
            writable: &self.script_writable,
            masked: &masked,
            home: Some(self.home.as_os_str()),
            inputs: &[],
            network: orbit_exec::ScriptSandboxNetwork::None,
        };
        self.normalize(
            &orbit_exec::compile_macos_script_profile(&orbit_common::Env::capture(), &spec)
                .expect("script profile"),
        )
    }

    fn render_build_macos(&self, network: BuildPhaseNetwork) -> String {
        self.normalize(&orbit_exec::compile_macos_build_profile(
            &orbit_common::Env::capture(),
            &self.build_spec(network),
        ))
    }

    /// The build argv with the host's system runtime binds elided: which of
    /// `/lib64`, `/etc/pki` or `/etc/gai.conf` exist, and which are links,
    /// depends on the distribution, not the policy. Every fixture path, the
    /// namespaces and the write bind are kept.
    #[cfg(target_os = "linux")]
    fn render_build_linux(&self, network: BuildPhaseNetwork) -> String {
        let argv = [
            self.home.join(".cargo/bin/cargo").display().to_string(),
            "build".to_string(),
        ];
        let args = orbit_exec::compile_linux_build_argv(
            &orbit_common::Env::capture(),
            &self.build_spec(network),
            &argv,
            &self.build_dir.join("src"),
        );
        let mut lines: Vec<String> = Vec::new();
        let mut elided = false;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            let arity = match arg.as_str() {
                "--ro-bind" | "--bind" | "--symlink" => 2,
                "--proc" | "--dev" | "--tmpfs" | "--remount-ro" | "--chdir" => 1,
                "--" => args.len() - index - 1,
                _ => 0,
            };
            let operands = &args[index + 1..(index + 1 + arity).min(args.len())];
            let system = matches!(arg.as_str(), "--ro-bind" | "--symlink")
                && operands
                    .last()
                    .is_some_and(|target| !target.starts_with(&*self.root.to_string_lossy()));
            if system {
                if !elided {
                    lines.push("(system runtime binds: host-dependent, elided)".to_string());
                    elided = true;
                }
            } else {
                let mut line = arg.clone();
                for operand in operands {
                    line.push(' ');
                    line.push_str(operand);
                }
                lines.push(line);
            }
            index += 1 + arity;
        }
        self.normalize(&(lines.join("\n") + "\n"))
    }

    fn dotenv_denies(root: &Path) -> Vec<String> {
        ["**/.env", "**/.env.*", "**/*.env", "**/*.env.*"]
            .iter()
            .map(|pattern| format!("!{}/{pattern}", root.display()))
            .collect()
    }

    fn cases(&self) -> Vec<Case> {
        let worktree = self.worktree.display().to_string();
        let auto_tasks_deny = format!("!{}/.orbit/auto_tasks/**", self.repo.display());

        let mut leaf_modify = vec![
            format!("{worktree}/**"),
            format!("!{worktree}/.orbit/**"),
            format!("{worktree}/.orbit/tmp/**"),
        ];
        leaf_modify.extend(Self::dotenv_denies(&self.worktree));
        leaf_modify.push(Self::host_cache(&self.global));
        leaf_modify.push(auto_tasks_deny.clone());
        leaf_modify.push(format!("!{}/cache/bin/**", self.global.display()));

        // A write deny two directories below what a re-allow makes writable
        // again, inside a subtree an earlier deny had closed.
        let nested_modify = vec![
            format!("{worktree}/**"),
            format!("!{worktree}/src/**"),
            format!("{worktree}/src/generated/**"),
            format!("!{worktree}/src/generated/schema/v1/**"),
        ];

        let reviewer_modify = vec![auto_tasks_deny];

        let redirected_modify = vec![
            format!("{}/src/**", self.repo.display()),
            Self::host_cache(&self.redirected_global),
        ];

        let read = |root: &Path| {
            let mut rules = vec![format!("{}/**", root.display())];
            rules.extend(Self::dotenv_denies(root));
            rules
        };

        vec![
            Case {
                name: "leaf_worker",
                provider: "codex",
                profile: profile("implementer", read(&self.worktree), leaf_modify),
                #[cfg(target_os = "linux")]
                cwd: self.worktree.clone(),
                #[cfg(target_os = "linux")]
                managed_worktree: true,
                kind: CaseKind::Agent,
            },
            Case {
                name: "nested_deny",
                provider: "codex",
                profile: profile("implementer", read(&self.worktree), nested_modify),
                #[cfg(target_os = "linux")]
                cwd: self.worktree.clone(),
                #[cfg(target_os = "linux")]
                managed_worktree: true,
                kind: CaseKind::Agent,
            },
            Case {
                name: "reviewer",
                provider: "claude",
                profile: profile("reviewer", read(&self.inspection), reviewer_modify),
                #[cfg(target_os = "linux")]
                cwd: self.inspection.clone(),
                #[cfg(target_os = "linux")]
                managed_worktree: false,
                kind: CaseKind::Agent,
            },
            Case {
                name: "plugin_backend",
                provider: "plugin",
                profile: profile(
                    "plugin",
                    vec![
                        format!("{}/**", self.plugin_root.display()),
                        format!("{}/**", self.plugin_state.display()),
                    ],
                    vec![format!("{}/**", self.plugin_state.display())],
                ),
                #[cfg(target_os = "linux")]
                cwd: self.plugin_state.clone(),
                #[cfg(target_os = "linux")]
                managed_worktree: false,
                kind: CaseKind::PluginBackend,
            },
            Case {
                name: "provider_credentials",
                provider: "codex",
                profile: profile(
                    "implementer",
                    read(&self.repo),
                    vec![format!("{}/src/**", self.repo.display())],
                ),
                #[cfg(target_os = "linux")]
                cwd: self.repo.clone(),
                #[cfg(target_os = "linux")]
                managed_worktree: false,
                kind: CaseKind::ProviderPair("claude"),
            },
            Case {
                name: "redirected_global_runtime_store",
                provider: "claude",
                profile: profile("implementer", read(&self.repo), redirected_modify),
                #[cfg(target_os = "linux")]
                cwd: self.repo.clone(),
                #[cfg(target_os = "linux")]
                managed_worktree: false,
                kind: CaseKind::Agent,
            },
        ]
    }

    fn mask_targets(&self) -> Vec<PathBuf> {
        vec![
            self.global.join("state/plugins"),
            self.global.join("state/plugin-secrets"),
            self.global.join("state/decision-channels"),
        ]
    }

    fn mask_files(&self) -> Vec<PathBuf> {
        vec![self.global.join("clock.env")]
    }

    fn plugin_read_denies(&self) -> Vec<PathBuf> {
        [
            "state/plugin-callbacks",
            "plugins/.grants",
            "state/plugins",
            "state/plugin-secrets",
            "state/decision-channels",
        ]
        .iter()
        .map(|relative| self.global.join(relative))
        .collect()
    }

    fn render_macos(&self, case: &Case) -> String {
        let env = orbit_common::Env::capture();
        let compile = |provider: &str| {
            let mut text =
                compile_macos_sandbox_profile(&env, &case.profile, provider).expect("compile SBPL");
            match case.kind {
                CaseKind::Agent | CaseKind::ProviderPair(_) => {
                    let mut targets = self.mask_targets();
                    // Render the macOS policy on every host, regardless of the
                    // platform running this portable compiler golden.
                    targets.push(self.home.join(".orbit/ssh"));
                    append_macos_subpath_mask(&mut text, &targets);
                    append_macos_file_mask(&mut text, &self.mask_files());
                }
                CaseKind::PluginBackend => {
                    append_macos_read_boundary(
                        &mut text,
                        &env,
                        &case.profile,
                        &self.plugin_read_denies(),
                        std::slice::from_ref(&self.plugin_state),
                        &[],
                    )
                    .expect("append SBPL read boundary");
                    append_macos_network_access(&mut text, MacosNetworkAccess::None);
                }
            }
            format!(";; provider: {provider}\n{text}")
        };
        let mut text = compile(case.provider);
        if let CaseKind::ProviderPair(other) = case.kind {
            text.push('\n');
            text.push_str(&compile(other));
        }
        self.normalize(&text)
    }

    #[cfg(target_os = "linux")]
    fn render_linux(&self, case: &Case) -> String {
        if let CaseKind::PluginBackend = case.kind {
            return self.render_landlock(case);
        }
        let mask = orbit_exec::LinuxBwrapMask {
            sentinel: self.global.join("state/plugin-broker/masked"),
            targets: self.mask_targets(),
            files: self.mask_files(),
        };
        let plan = orbit_exec::compile_linux_bwrap_golden_argv(
            &orbit_common::Env::capture(),
            &case.profile,
            &orbit_exec::LinuxBwrapCommand {
                program: "/usr/bin/true",
                args: &[],
                cwd: Some(&case.cwd),
                managed_worktree: case.managed_worktree,
            },
            Vec::new(),
            Some(&mask),
            None,
        )
        .expect("compile Bubblewrap plan");
        let mut lines: Vec<String> = vec![format!("wrapper: {}", plan.wrapper)];
        let mut after_separator = false;
        let mut previous = "";
        // The real /run/user/<uid> exists only on hosts with a login session.
        // The pinned XDG runtime above exercises the same mandatory mask;
        // omit the host-dependent duplicate from these portable goldens.
        // SAFETY: getuid has no arguments or memory-safety preconditions.
        let host_runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
            .canonicalize()
            .ok();
        // Host root entries are elided by the render-only test-support compiler.
        let mut argv = plan.args.iter().peekable();
        while let Some(arg) = argv.next() {
            if arg == "--tmpfs"
                && argv
                    .peek()
                    .is_some_and(|path| host_runtime.as_deref() == Some(Path::new(path.as_str())))
            {
                argv.next();
                continue;
            }
            if arg == "--share-net" && !after_separator {
                lines.push(arg.clone());
                while let Some(option) =
                    argv.next_if(|s| matches!(s.as_str(), "--ro-bind" | "--symlink"))
                {
                    let source = argv.next().expect("root source");
                    let destination = argv.next().expect("root destination");
                    assert_eq!(Path::new(destination).parent(), Some(Path::new("/")));
                    assert!(!matches!(destination.as_str(), "/dev" | "/proc" | "/tmp"));
                    if option == "--ro-bind" {
                        assert_eq!(source, destination);
                    }
                }
                lines.push("<read-only host entries>".to_string());
                continue;
            }
            let starts_option = !after_separator && arg.starts_with("--");
            if arg == "--" {
                after_separator = true;
            }
            let rendered = if matches!(previous, "--bind-fd" | "--ro-bind-fd") {
                "<fd>"
            } else {
                arg.as_str()
            };
            match lines.last_mut() {
                Some(line) if !starts_option && !after_separator => {
                    line.push(' ');
                    line.push_str(rendered);
                }
                _ => lines.push(rendered.to_string()),
            }
            previous = arg;
        }
        for dropped in &plan.dropped_grants {
            lines.push(format!(
                "dropped grant: {} (anchor {})",
                dropped.rule,
                dropped.anchor.display()
            ));
        }
        self.normalize(&(lines.join("\n") + "\n"))
    }

    /// The Landlock grants under the fixture root. Host grants (the dynamic
    /// loader, `PATH` directories) depend on the machine, not the policy.
    #[cfg(target_os = "linux")]
    fn render_landlock(&self, case: &Case) -> String {
        let boundary = orbit_exec::LandlockBoundary {
            read: vec![self.plugin_root.clone(), self.plugin_state.clone()],
            read_denies: self.plugin_read_denies(),
            read_exclusions: Vec::new(),
            write: vec![self.plugin_state.clone()],
            write_files: Vec::new(),
            deny_tcp: true,
        };
        let request = orbit_exec::ExecRequest {
            program: self.plugin_root.join("backend.sh").display().to_string(),
            args: Vec::new(),
            current_dir: Some(case.cwd.display().to_string()),
            timeout_ms: None,
            stdin_mode: orbit_exec::StdinMode::Null,
            environment_mode: orbit_exec::EnvironmentMode::ClearAndSet(Vec::new()),
            debug: false,
        };
        let grants = orbit_exec::linux_landlock_boundary_grants(
            &orbit_common::Env::capture(),
            &request,
            &boundary,
        )
        .expect("compile Landlock grants");
        let mut lines = vec![format!("deny_tcp: {}", boundary.deny_tcp)];
        lines.extend(
            grants
                .iter()
                .filter(|grant| grant.path.starts_with(&self.root))
                .map(|grant| format!("{:?} {}", grant.grant, grant.path.display())),
        );
        self.normalize(&(lines.join("\n") + "\n"))
    }

    /// Replace the fixture root with `<ROOT>` and the fixture `HOME` with
    /// `<HOME>`, in plain spelling and both SBPL regex spellings.
    fn normalize(&self, text: &str) -> String {
        let mut text = text.to_string();
        for (path, label) in [(&self.home, "<HOME>"), (&self.root, "<ROOT>")] {
            let plain = path.display().to_string();
            text = text
                .replace(&sbpl_regex_spelling(&plain, true), label)
                .replace(&sbpl_regex_spelling(&plain, false), label)
                .replace(&plain, label);
        }
        text
    }
}

/// Kills and reaps the renderer however the parent leaves.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn compiled_sandbox_profiles_match_their_goldens() {
    // Under `/tmp` on every platform so the Linux scratch-anchor mounts, which
    // depend on where the fixture sits relative to `/tmp`, render the same on
    // every host whatever its `TMPDIR`.
    let root = tempfile::tempdir_in("/tmp").expect("fixture root");
    let output = tempfile::tempdir().expect("render output");
    run_child(root.path(), output.path());

    let mut rendered = Vec::new();
    for entry in std::fs::read_dir(output.path()).expect("rendered cases") {
        let entry = entry.expect("rendered case");
        let platform = entry.file_name().to_string_lossy().into_owned();
        for case in std::fs::read_dir(entry.path()).expect("platform cases") {
            let case = case.expect("case");
            rendered.push(format!("{platform}/{}", case.file_name().to_string_lossy()));
        }
    }
    rendered.sort();
    assert!(
        !rendered.is_empty(),
        "the child rendered no cases from {}",
        output.path().display()
    );

    let mut drifted = Vec::new();
    for name in &rendered {
        let actual = std::fs::read_to_string(output.path().join(name)).expect("rendered case");
        if !golden_matches(name, &actual) {
            drifted.push(name.clone());
        }
    }
    assert!(
        drifted.is_empty(),
        "{drifted:?} drifted from the checked-in sandbox goldens (diffs above). If the policy \
         change is intended, regenerate with `make goldens UPDATE=1` and explain the diff in \
         the PR."
    );

    // A golden whose case was removed would otherwise go stale unnoticed.
    for platform in rendered_platforms(&rendered) {
        let dir = golden_dir().join(&platform);
        for entry in std::fs::read_dir(&dir).expect("golden dir") {
            let name = format!(
                "{platform}/{}",
                entry.expect("golden").file_name().to_string_lossy()
            );
            assert!(
                rendered.contains(&name),
                "{name} has no case any more; delete it (or regenerate with `make goldens \
                 UPDATE=1`)"
            );
        }
    }
}

/// Re-executed by [`compiled_sandbox_profiles_match_their_goldens`] with a
/// cleared environment. Does nothing when run any other way.
#[test]
#[ignore = "child of compiled_sandbox_profiles_match_their_goldens"]
fn render_compiled_profiles_in_a_pinned_environment() {
    let (Some(output), Some(root)) = (std::env::var_os(OUTPUT_ENV), std::env::var_os(ROOT_ENV))
    else {
        return;
    };
    let fixture = Fixture::create(Path::new(&root));
    let output = PathBuf::from(output);
    let macos = output.join("macos");
    std::fs::create_dir_all(&macos).expect("macos output");
    for case in fixture.cases() {
        let text = fixture.render_macos(&case);
        std::fs::write(macos.join(format!("{}.sbpl", case.name)), text).expect("write sbpl");
    }
    let text = fixture.render_build_macos(BuildPhaseNetwork::None);
    std::fs::write(macos.join("plugin_build_offline.sbpl"), text).expect("write build sbpl");
    for (name, cwd_writable) in SCRIPT_CASES {
        let text = fixture.render_script_macos(cwd_writable);
        std::fs::write(macos.join(format!("{name}.sbpl")), text).expect("write script sbpl");
    }
    #[cfg(target_os = "linux")]
    {
        let linux = output.join("linux");
        std::fs::create_dir_all(&linux).expect("linux output");
        for case in fixture.cases() {
            let text = fixture.render_linux(&case);
            std::fs::write(linux.join(format!("{}.txt", case.name)), text).expect("write plan");
        }
        for (name, network) in BUILD_CASES {
            let text = fixture.render_build_linux(network);
            std::fs::write(linux.join(format!("{name}.txt")), text).expect("write build plan");
        }
    }
}

fn run_child(root: &Path, output: &Path) {
    let root = root.canonicalize().expect("canonical fixture root");
    let logs = tempfile::tempdir().expect("child logs");
    let stdout_path = logs.path().join("stdout.log");
    let stderr_path = logs.path().join("stderr.log");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", root.join("home"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env(OUTPUT_ENV, output)
        .env(ROOT_ENV, &root)
        .args([
            "--exact",
            CHILD_TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .current_dir(&root)
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path).expect("stdout log"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr log"));
    let mut child = ChildGuard(command.spawn().expect("spawn renderer"));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("poll renderer") {
            break Some(status);
        }
        if started.elapsed() > CHILD_DEADLINE {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(child);
    let read = |path: &Path| {
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|mut file| file.read_to_string(&mut text))
            .expect("read child log");
        text
    };
    let (stdout, stderr) = (read(&stdout_path), read(&stderr_path));
    let status = status
        .unwrap_or_else(|| panic!("renderer ran past {CHILD_DEADLINE:?}:\n{stdout}\n{stderr}"));
    orbit_common::test_env::assert_child_test_passed(CHILD_TEST, status, stdout, stderr);
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sandbox_profile_goldens")
}

fn rendered_platforms(rendered: &[String]) -> Vec<String> {
    let mut platforms: Vec<String> = rendered
        .iter()
        .filter_map(|name| {
            name.split_once('/')
                .map(|(platform, _)| platform.to_string())
        })
        .collect();
    platforms.dedup();
    platforms
}

/// Compare with (or, under [`UPDATE_ENV`], overwrite) one golden. Prints a
/// line diff on drift so every mismatching case shows in one run.
fn golden_matches(name: &str, actual: &str) -> bool {
    let path = golden_dir().join(name);
    if std::env::var(UPDATE_ENV).as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().expect("golden parent")).expect("golden dir");
        std::fs::write(&path, actual)
            .unwrap_or_else(|error| panic!("write golden {}: {error}", path.display()));
        return true;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    if expected == actual {
        return true;
    }
    eprintln!("--- {name} (golden)\n+++ {name} (compiled)");
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    for line in &expected_lines {
        if !actual_lines.contains(line) {
            eprintln!("-{line}");
        }
    }
    for line in &actual_lines {
        if !expected_lines.contains(line) {
            eprintln!("+{line}");
        }
    }
    false
}

fn profile(name: &str, read: Vec<String>, modify: Vec<String>) -> ResolvedFsProfile {
    ResolvedFsProfile {
        name: name.to_string(),
        read,
        modify,
        skip_rustdoc_env_pages: false,
    }
}

/// How the SBPL compiler spells a literal path inside a `(regex ...)`
/// filter: metacharacters escaped, letters case-folded to `[Aa]` for a policy
/// glob (`case_fold`) but not for a provider state file, then the whole string
/// SBPL-escaped.
fn sbpl_regex_spelling(path: &str, case_fold: bool) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if case_fold && c.is_ascii_alphabetic() {
            out.push('[');
            out.push(c.to_ascii_uppercase());
            out.push(c.to_ascii_lowercase());
            out.push(']');
        } else {
            if matches!(
                c,
                '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\'
            ) {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out.replace('\\', "\\\\")
}

#[cfg(target_os = "linux")]
#[test]
fn host_root_validation_rejects_untrusted_metadata() {
    use orbit_exec::render_test_host_entries;
    let entries = [("/bin", Some(("usr/bin", 0))), ("/etc", None)];
    for (uid, mode) in [(1000, 0o755), (0, 0o775), (0, 0o757)] {
        assert_eq!(
            render_test_host_entries(uid, mode, &entries)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
    let bad_link = [("/bin", Some(("usr/bin", 1000)))];
    assert_eq!(
        render_test_host_entries(0, 0o755, &bad_link)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        render_test_host_entries(0, 0o755, &entries).unwrap(),
        ["--symlink", "usr/bin", "/bin", "--ro-bind", "/etc", "/etc"]
    );
}
