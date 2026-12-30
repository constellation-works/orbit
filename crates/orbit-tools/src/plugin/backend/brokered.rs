//! The profile of a backend the host spawns on an agent's behalf (design
//! `docs/design/plugins/specs/agent-call-broker.md` §5).
//!
//! A backend spawned inside the agent sandbox inherits the agent's
//! restrictions. One the host broker spawns does not, so its profile is
//! compiled from both sides: the plugin profile [`PluginBackendSpec::sandbox_profile`]
//! builds, narrowed by the calling run's resolved filesystem profile. The
//! plugin's own `{{plugin_state}}` is the single path that may exceed the
//! agent profile. A backend granted `unsandboxed` is refused here: it would
//! run with no confinement to carry the caller's restrictions. The
//! non-brokered profile is untouched.

use orbit_types::policy::render_glob_path;
use regex::Regex;

use super::*;

impl PluginBackendSpec {
    /// The boundary for a backend the host spawns on `caller`'s behalf: the
    /// plugin profile ∩ the caller's filesystem profile.
    ///
    /// - A write root or file survives only where the caller's `modify` rules,
    ///   evaluated last-match-wins, allow it, and only when no `modify`
    ///   exclusion names a path already beneath it: a kernel write grant
    ///   cannot carve one out. Anything dropped is logged.
    /// - `{{plugin_state}}` is exempt. It stays readable and, with an
    ///   `fs.write` grant, writable, although the agent profile does not
    ///   reach it.
    /// - A read root at or beneath a caller read exclusion or a default
    ///   credential location is dropped; the exclusions themselves and the
    ///   credential locations are denied beneath every root that remains.
    /// - Every declared program must be on the caller's `proc.spawn`
    ///   allowlist.
    /// - A backend that runs unsandboxed (`backend.sandbox: none` with the
    ///   `unsandboxed` grant) is refused: nothing would enforce the caller's
    ///   profile on it. The operator's grant waives the plugin's own
    ///   sandbox, not the calling agent's.
    ///
    /// A rule the caller's profile negates is treated as a deny even where a
    /// later rule re-allows part of it: that costs the backend access, never
    /// widens it.
    pub fn brokered_sandbox_profile(
        &self,
        process_env: &orbit_common::Env,
        caller: &BrokeredCaller,
    ) -> Result<PluginSandboxProfile, OrbitError> {
        let mut ctx = ToolContext {
            env: process_env.clone(),
            ..ToolContext::default()
        };
        caller.restrict(&mut ctx);
        self.enforce_programs(&ctx, &self.provenance.name)?;

        // Before the profile expands anything from the worktree's name.
        let worktree = anchorable_worktree(&caller.worktree)?;
        let mut profile = self.sandbox_profile(process_env, Some(&caller.worktree))?;
        if profile.unsandboxed {
            return Err(OrbitError::PolicyDenied(format!(
                "plugin '{}' runs unsandboxed (`backend.sandbox: none`), so the host cannot hold \
                 it to the calling agent's sandbox; an agent cannot call it through the broker",
                self.provenance.name
            )));
        }
        let read_rules = CallerRules::anchor(&worktree, &caller.fs_profile.read)?;
        let modify_rules = CallerRules::anchor(&worktree, &caller.fs_profile.modify)?;
        let state_dir = physical_with_missing_tail(&profile.state_dir);
        let own_state = |path: &Path| physical_with_missing_tail(path).starts_with(&state_dir);

        let credentials = orbit_exec::default_credential_read_denies(process_env);
        profile.read.retain(|root| {
            if own_state(root) {
                return true;
            }
            let path = physical_with_missing_tail(root);
            let denied = read_rules.excludes_at_or_above(&path)
                || credentials
                    .iter()
                    .any(|credential| path.starts_with(physical_with_missing_tail(credential)));
            if denied {
                self.report_dropped_root(root, "read", "the calling agent may not read it");
            }
            !denied
        });
        for credential in credentials {
            if !profile.read_denies.contains(&credential) {
                profile.read_denies.push(credential);
            }
        }

        let existing_exclusions = modify_rules.existing_wildcard_matches()?;
        for folder in std::mem::take(&mut profile.write_folders) {
            let path = &folder.granted;
            if path.starts_with(&state_dir) {
                profile.write_folders.push(folder);
                continue;
            }
            let refusal = if !modify_rules.allows(path) {
                Some("the calling agent may not write it")
            } else if modify_rules.literal_exclusions_beneath(path)
                || existing_exclusions
                    .iter()
                    .any(|excluded| excluded.starts_with(path))
            {
                Some("the calling agent may not write a path beneath it")
            } else {
                None
            };
            match refusal {
                Some(reason) => self.report_dropped_root(&folder.requested, "write", reason),
                None => profile.write_folders.push(folder),
            }
        }
        let write_files = std::mem::take(&mut profile.write_files);
        for file in write_files {
            if file.starts_with(&state_dir) || modify_rules.allows(&file) {
                profile.write_files.push(file);
            } else {
                self.report_dropped_root(&file, "write", "the calling agent may not write it");
            }
        }
        let unheld: Vec<&str> = modify_rules
            .wildcard_exclusions()
            .filter(|pattern| {
                profile.write_folders.iter().any(|folder| {
                    !folder.granted.starts_with(&state_dir) && reaches(pattern, &folder.granted)
                })
            })
            .collect();
        if cfg!(target_os = "linux") && !unheld.is_empty() {
            tracing::warn!(
                target: "orbit.tools.plugin",
                plugin = %self.provenance.name,
                exclusions = unheld.join(" ").as_str(),
                "the calling agent's write exclusions can name paths inside a granted write root; \
                 Landlock cannot refuse a name they match that is created after spawn",
            );
        }

        profile.caller_read_exclusions = read_rules.exclusion_patterns();
        let (own, kept): (Vec<&Path>, Vec<&Path>) = profile
            .write_folders
            .iter()
            .map(|folder| folder.granted.as_path())
            .partition(|root| root.starts_with(&state_dir));
        let mut write_rules = modify_rules.seatbelt_write_rules(&kept, &profile.write_files);
        // `{{plugin_state}}` is the one widening, so it is re-allowed after
        // every caller rule rather than left to their order.
        write_rules.extend(own.into_iter().map(subtree_rule));
        profile.caller_write_rules = write_rules;
        Ok(profile)
    }

    fn report_dropped_root(&self, root: &Path, access: &str, reason: &str) {
        tracing::warn!(
            target: "orbit.tools.plugin",
            plugin = %self.provenance.name,
            access,
            root = %root.display(),
            reason,
            "a granted filesystem root is outside the calling agent's profile; it is not on the \
             brokered backend's sandbox profile",
        );
    }
}

/// One side of a caller's profile, every rule anchored to an absolute path so
/// it can be decided against the backend's absolute roots.
struct CallerRules {
    rules: Vec<CallerRule>,
}

impl CallerRules {
    /// Anchor `rules` at `worktree`. A rule that is already absolute carries
    /// real names, from the worktree or a runtime root the host resolved, so
    /// it is kept as written: off Windows a backslash in it is part of a name.
    fn anchor(worktree: &Path, rules: &[String]) -> Result<Self, OrbitError> {
        let worktree = render_glob_path(worktree);
        let worktree = worktree.trim_end_matches('/');
        let rules = rules
            .iter()
            .map(|rule| {
                let (negated, body) = rule
                    .strip_prefix('!')
                    .map_or((false, rule.as_str()), |body| (true, body));
                let mut body = if body.starts_with('/') && !cfg!(windows) {
                    body.to_string()
                } else {
                    body.replace('\\', "/")
                };
                while let Some(stripped) = body.strip_prefix("./") {
                    body = stripped.to_string();
                }
                let pattern = if body.starts_with('/') {
                    body
                } else if body.is_empty() || body == "." {
                    worktree.to_string()
                } else {
                    format!("{worktree}/{body}")
                };
                // The explicit plugin boundary also compiles these rules
                // with Landlock. Give it the conservative broad deny it can
                // represent, even when the caller's worker gets the stock
                // rustdoc exemption.
                let mut pattern = pattern;
                if negated && let Some(glob) = orbit_types::policy::dotenv_sidecar_glob(&pattern) {
                    pattern.truncate(glob.len());
                }
                let matcher = orbit_types::policy::compile_glob_regex(&pattern).map_err(|error| {
                    OrbitError::PolicyDenied(format!(
                        "the calling agent's filesystem rule `{rule}` is not a valid glob: {error}"
                    ))
                })?;
                Ok(CallerRule {
                    negated,
                    pattern,
                    matcher,
                })
            })
            .collect::<Result<_, OrbitError>>()?;
        Ok(Self { rules })
    }

    /// Last matching rule wins; a path no rule matches is not allowed.
    fn allows(&self, path: &Path) -> bool {
        let path = render_glob_path(path);
        self.rules
            .iter()
            .rev()
            .find(|rule| rule.matcher.is_match(&path))
            .is_some_and(|rule| !rule.negated)
    }

    fn exclusions(&self) -> impl Iterator<Item = &CallerRule> {
        self.rules.iter().filter(|rule| rule.negated)
    }

    fn exclusion_patterns(&self) -> Vec<String> {
        self.exclusions().map(|rule| rule.pattern.clone()).collect()
    }

    /// These rules replayed in order after the plugin's own write grants, for
    /// a profile that is last-match-wins: every exclusion as written, and
    /// every grant clipped to the write roots and files the backend kept.
    ///
    /// Replaying the exclusions alone would deny a kept root the caller
    /// re-allows beneath one (`.orbit/tmp/**` under `.orbit/**`); replaying
    /// the grants unclipped would hand the backend the agent's whole write
    /// set. A wildcard grant whose literal prefix sits above a kept root has
    /// no clipped form and is left out, which only narrows.
    fn seatbelt_write_rules(&self, roots: &[&Path], files: &[PathBuf]) -> Vec<String> {
        let mut out = Vec::new();
        let mut excluded = false;
        for rule in &self.rules {
            if rule.negated {
                out.push(format!("!{}", rule.pattern));
                excluded = true;
                continue;
            }
            // A grant before any exclusion has nothing to re-allow.
            if !excluded {
                continue;
            }
            for root in roots {
                if covers(&rule.pattern, root) {
                    out.push(subtree_rule(root));
                } else if within(&rule.pattern, root) {
                    out.push(rule.pattern.clone());
                }
            }
            for file in files {
                if rule.matcher.is_match(&render_glob_path(file)) {
                    out.push(file.to_string_lossy().into_owned());
                }
            }
        }
        out
    }

    fn wildcard_exclusions(&self) -> impl Iterator<Item = &str> {
        self.exclusions()
            .map(|rule| rule.pattern.as_str())
            .filter(|pattern| literal_root(pattern).is_none())
    }

    /// Whether an exclusion names `path` or one of its ancestors: a read
    /// root there would hand the backend what the agent may not read.
    fn excludes_at_or_above(&self, path: &Path) -> bool {
        path.ancestors().any(|ancestor| {
            let ancestor = render_glob_path(ancestor);
            self.exclusions()
                .any(|rule| rule.matcher.is_match(&ancestor))
        })
    }

    /// Whether an exact or subtree exclusion names a path at or beneath
    /// `root`, present or not.
    fn literal_exclusions_beneath(&self, root: &Path) -> bool {
        self.exclusions()
            .filter_map(|rule| literal_root(&rule.pattern))
            .any(|excluded| physical_with_missing_tail(&excluded).starts_with(root))
    }

    /// The paths the wildcard exclusions match now.
    fn existing_wildcard_matches(&self) -> Result<Vec<PathBuf>, OrbitError> {
        let wildcard: Vec<String> = self.wildcard_exclusions().map(str::to_string).collect();
        if wildcard.is_empty() {
            return Ok(Vec::new());
        }
        Ok(orbit_exec::existing_glob_matches(&wildcard)?
            .into_iter()
            .collect())
    }
}

struct CallerRule {
    negated: bool,
    /// The absolute pattern, in the profile's glob grammar.
    pattern: String,
    matcher: Regex,
}

/// The physical worktree the caller's rules are anchored at.
///
/// A rule cannot spell a name that is not UTF-8 text, so an exclusion anchored
/// there would name nothing. The name as given counts too: the plugin's own
/// `{{workspace}}` roots are rendered from it.
fn anchorable_worktree(given: &Path) -> Result<PathBuf, OrbitError> {
    let physical = physical_with_missing_tail(given);
    for path in [given, &physical] {
        if path.to_str().is_none() {
            return Err(OrbitError::PolicyDenied(format!(
                "the worktree `{}` has a name that is not UTF-8 text, so the calling agent's \
                 filesystem rules cannot be anchored at it",
                path.display()
            )));
        }
    }
    Ok(physical)
}

/// The path an exact or `<path>/**` pattern names; `None` for a pattern with
/// a wildcard anywhere else.
fn literal_root(pattern: &str) -> Option<PathBuf> {
    let body = pattern.strip_suffix("/**").unwrap_or(pattern);
    (!body.contains(['*', '?'])).then(|| PathBuf::from(body))
}

/// Whether `pattern` grants everything at and beneath `root`.
fn covers(pattern: &str, root: &Path) -> bool {
    match pattern.strip_suffix("/**") {
        Some(prefix) if !prefix.contains(['*', '?']) => root.starts_with(prefix),
        Some(_) | None => literal_root(pattern).is_some_and(|exact| exact == root),
    }
}

/// Whether everything `pattern` names lies beneath `root`.
///
/// A wildcard reaches siblings of the component it sits in, so only the
/// directory part of the literal prefix counts: `/wt/build*` names `/wt/build.sh`
/// beside the root `/wt/build`, and is not within it.
fn within(pattern: &str, root: &Path) -> bool {
    let Some(wildcard) = pattern.find(['*', '?']) else {
        return Path::new(pattern).starts_with(root);
    };
    let literal = &pattern[..wildcard];
    let directory = &literal[..literal.rfind('/').map_or(0, |slash| slash + 1)];
    Path::new(directory).starts_with(root)
}

/// A resolved directory as a subtree rule in the profile grammar.
fn subtree_rule(root: &Path) -> String {
    format!("{}/**", root.display())
}

/// Whether a wildcard `pattern` can name a path beneath the resolved `root`:
/// its literal prefix and the root share a line of descent.
fn reaches(pattern: &str, root: &Path) -> bool {
    let wildcard = pattern.find(['*', '?']).unwrap_or(pattern.len());
    let literal = &pattern[..wildcard];
    let prefix = Path::new(&literal[..literal.rfind('/').unwrap_or(0).max(1)]);
    root.starts_with(prefix) || prefix.starts_with(root)
}
