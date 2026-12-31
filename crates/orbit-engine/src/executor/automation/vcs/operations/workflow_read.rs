//! Finite supported REST-read commands and their trusted runner bindings.

use orbit_common::OrbitError;
use orbit_common::env_vars;
use serde_json::Value;

use super::prerequisite::unreadable;

const STATE_PROJECTION: &str = "if .merged == true then \"state=merged\"\n  elif .state == \"open\" or .state == \"closed\" then \"state=\" + .state\n  else error(\"Unexpected pull request state\") end";

/// Most sibling jobs one scope-gated job may wait for besides its root and
/// scope. The form is finite: a longer list refuses.
const MAX_SIBLING_NEEDS: usize = 4;

enum LiveStateRead {
    Strict,
    FailSoft,
}

/// Result of validating a job's PR-emission condition.
pub(super) enum PrEmission {
    /// Runs (or skips under its own unchanged name) on every PR `synchronize`.
    Guaranteed,
    /// Gated on a PR label (optionally also `workflow_dispatch`), so it
    /// guarantees no PR context on `synchronize`.
    LabelGated,
}

/// Bind the failed API step to the prerequisite's source, not arbitrary log
/// text from an unrelated job/step. Certify every step the failed job repeats;
/// supported command shapes are REST reads with only isolated runner output.
/// Arbitrary scripts, actions and execution overrides never qualify.
pub(super) fn api_step(
    workflow: &Value,
    prerequisite: &str,
    failed_step: &str,
) -> Result<(), OrbitError> {
    let job = &workflow["jobs"][prerequisite];
    if !matches!(
        job["runs-on"].as_str(),
        Some("ubuntu-latest" | "ubuntu-22.04" | "ubuntu-24.04")
    ) || job.get("container").is_some()
        || job.get("services").is_some()
        || job.get("environment").is_some()
    {
        return Err(unreadable("unsupported prerequisite execution environment"));
    }
    for env in [workflow.get("env"), job.get("env")].into_iter().flatten() {
        safe_environment(env)?;
    }
    let steps = workflow["jobs"][prerequisite]["steps"]
        .as_array()
        .filter(|steps| !steps.is_empty() && steps.len() <= 100)
        .ok_or_else(|| unreadable("prerequisite source steps"))?;
    let matching = steps
        .iter()
        .filter(|step| step["name"].as_str() == Some(failed_step))
        .collect::<Vec<_>>();
    let [_] = matching.as_slice() else {
        return Err(unreadable("failed step has no unique source command"));
    };
    for candidate in steps {
        supported_step(workflow, prerequisite, candidate)?;
    }
    Ok(())
}

pub(super) fn safe_environment(env: &Value) -> Result<(), OrbitError> {
    let env = env
        .as_object()
        .ok_or_else(|| unreadable("ambiguous prerequisite environment"))?;
    for (key, value) in env {
        if matches!(key.as_str(), env_vars::GH_TOKEN | env_vars::GITHUB_TOKEN) {
            if !matches!(
                value.as_str(),
                Some("${{ github.token }}" | "${{ secrets.GITHUB_TOKEN }}")
            ) {
                return Err(unreadable("unsupported prerequisite credential source"));
            }
        } else if key == "PR_NUMBER" {
            if value.as_str() != Some("${{ github.event.pull_request.number }}") {
                return Err(unreadable("unsupported prerequisite PR binding"));
            }
        } else if key == "GH_REPO" {
            if value.as_str() != Some("${{ github.repository }}") {
                return Err(unreadable("unsupported prerequisite repository source"));
            }
        } else if key.starts_with("BASH_")
            || key.starts_with("GH_")
            || key.starts_with("GITHUB_")
            || key.starts_with("LD_")
            || key.starts_with("DYLD_")
            || matches!(
                key.as_str(),
                env_vars::PATH
                    | "BASH_ENV"
                    | "ENV"
                    | "SHELLOPTS"
                    | "BASHOPTS"
                    | env_vars::HOME
                    | env_vars::XDG_CONFIG_HOME
            )
        {
            return Err(unreadable("unsupported prerequisite environment override"));
        }
    }
    Ok(())
}

fn supported_step(workflow: &Value, prerequisite: &str, step: &Value) -> Result<(), OrbitError> {
    if let Some(env) = step.get("env") {
        safe_environment(env)?;
    }
    let command = step["run"]
        .as_str()
        .ok_or_else(|| unreadable("failed step has no source command"))?;
    let shell = [
        step.get("shell"),
        workflow["jobs"][prerequisite].pointer("/defaults/run/shell"),
        workflow.pointer("/defaults/run/shell"),
    ]
    .into_iter()
    .flatten()
    .next();
    if step.get("uses").is_some()
        || step.get("working-directory").is_some()
        || workflow["jobs"][prerequisite]
            .pointer("/defaults/run/working-directory")
            .is_some()
        || workflow
            .pointer("/defaults/run/working-directory")
            .is_some()
        || shell.is_some_and(|shell| !matches!(shell.as_str(), Some("bash" | "sh")))
        || !(literal_api_read(command)
            || projected_api_read(command)
            || fail_soft_pr_read(command)
            || legacy_api_read(command, workflow, prerequisite, step))
    {
        return Err(unreadable("failed step is not a source-bound API read"));
    }
    Ok(())
}

/// A bounded allowlist rather than shell tokenization: quoting, expansion,
/// comments, redirection and composition all hold. Unknown gh options also
/// hold, including field/input flags that silently change GET to POST.
fn literal_api_read(command: &str) -> bool {
    let command = command.trim_matches([' ', '\t', '\r', '\n']);
    if !command
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b" \t/._-{}=".contains(&byte))
    {
        return false;
    }
    if command.contains(['\n', '\r']) {
        return false;
    }
    let mut words = command.split_ascii_whitespace();
    if words.next() != Some("gh") || words.next() != Some("api") {
        return false;
    }
    let mut endpoint = false;
    let mut method = false;
    while let Some(word) = words.next() {
        match word {
            "--method" | "-X" if !method => {
                if words.next() != Some("GET") {
                    return false;
                }
                method = true;
            }
            "--method=GET" | "-XGET" if !method => method = true,
            _ => {
                // Repository REST paths are supported. In particular, `graphql`
                // defaults to POST even without fields or an explicit method.
                if endpoint
                    || !word.starts_with("repos/")
                    || word.len() <= "repos/".len()
                    || word.contains('=')
                    || word
                        .replace("{owner}", "")
                        .replace("{repo}", "")
                        .contains(['{', '}'])
                {
                    return false;
                }
                endpoint = true;
            }
        }
    }
    endpoint
}

/// An additional single-command form: explicit GET, one single-quoted REST
/// endpoint, gh's in-process JSON projection, and the isolated runner output
/// file. This is an exact command shape, not a shell parser. Only the provider's
/// numeric PR expression can be interpolated; neither quoted argument can
/// escape into shell syntax. No pipeline, action, setup command or arbitrary
/// destination is admitted.
fn projected_api_read(command: &str) -> bool {
    let Some(body) = command
        .trim()
        .strip_prefix("gh api --method GET '")
        .and_then(|body| body.strip_suffix("' >> \"$GITHUB_OUTPUT\""))
    else {
        return false;
    };
    let Some((endpoint, projection)) = body.split_once("' --jq '") else {
        return false;
    };
    // Only a bounded scalar can reach the output file. Arbitrary jq programs
    // can recurse, emit additional output bindings or expose environment data.
    if projection.trim() != STATE_PROJECTION {
        return false;
    }
    let endpoint = endpoint.replace("${{ github.event.pull_request.number }}", "1");
    !endpoint.contains('\'') && literal_api_read(&format!("gh api --method GET {endpoint}"))
}

/// One fixed read, including its error path. Only the live response can emit
/// open/closed/merged; failure discards stdout (including raw API error bodies)
/// and emits unknown. Empty successful reads also emit unknown.
/// The numeric count cannot inject another runner output binding. Never infer
/// fallback state from an event payload: it may predate a close or reopen.
fn fail_soft_pr_read(command: &str) -> bool {
    const READ: &str = r#"if outputs="$(gh api --method GET 'repos/{owner}/{repo}/pulls/${{ github.event.pull_request.number }}' --jq '
  (if .merged == true then "state=merged"
    elif .state == "open" or .state == "closed" then "state=" + .state
    else error("Unexpected pull request state") end),
  (if (.changed_files | type) == "number"
    then "changed_files=" + (.changed_files | tostring)
    else "changed_files=" end)
')" && [ -n "$outputs" ]; then
  printf '%s\n' "$outputs" >> "$GITHUB_OUTPUT"
else
  printf '%s\n' 'state=unknown' 'changed_files=' >> "$GITHUB_OUTPUT"
  echo "::warning::Live PR state unavailable; continuing CI without a live state."
fi"#;
    command.trim() == READ
}

/// The historical composed read is a finite template, not a shell language.
/// Its endpoint uses only runner repository / provider numeric PR bindings;
/// jq produces one of three fixed scalars, consumed by local output and log.
fn legacy_api_read(command: &str, workflow: &Value, job: &str, step: &Value) -> bool {
    const LEGACY: &str = "set -euo pipefail\nstate=\"$(gh api \"repos/${GITHUB_REPOSITORY}/pulls/${PR_NUMBER}\" | jq -er '\n  if .merged == true then \"merged\"\n  elif .state == \"open\" or .state == \"closed\" then .state\n  else error(\"Unexpected pull request state\") end\n')\"\necho \"state=$state\" >> \"$GITHUB_OUTPUT\"\necho \"PR #${PR_NUMBER} live state: $state\"";
    let binding = |key: &str| {
        step["env"]
            .get(key)
            .or_else(|| workflow["jobs"][job]["env"].get(key))
            .or_else(|| workflow["env"].get(key))
            .and_then(Value::as_str)
    };
    command.trim() == LEGACY
        && step["shell"] == "bash"
        && binding("PR_NUMBER") == Some("${{ github.event.pull_request.number }}")
        && matches!(
            binding(env_vars::GH_TOKEN),
            Some("${{ github.token }}" | "${{ secrets.GITHUB_TOKEN }}")
        )
}

/// Exact label-gated job condition: runs on a pull request only when it
/// carries a literal label (optionally also on manual `workflow_dispatch`).
/// This recognizes no general expression or shell syntax.
fn label_gated_condition(condition: &str) -> bool {
    let Some(expr) = condition
        .strip_prefix("${{ ")
        .and_then(|rest| rest.strip_suffix(" }}"))
    else {
        return false;
    };
    let label_expr = expr
        .strip_prefix("github.event_name == 'workflow_dispatch' || ")
        .unwrap_or(expr);
    let Some(label) = label_expr
        .strip_prefix("contains(github.event.pull_request.labels.*.name, '")
        .and_then(|rest| rest.strip_suffix("')"))
    else {
        return false;
    };
    !label.is_empty()
        && label.len() <= 100
        && label.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        })
}

/// Finite PR-emission condition forms, sharing the existing source-bound REST
/// projection verifier. This recognizes no general expression or shell syntax.
///
/// Admitted forms, by `needs` and `if`:
/// - neither, or no `needs` and the literal PR-event condition;
/// - no `needs` and the exact literal label-gate condition (optionally with
///   `workflow_dispatch`), classified as [`PrEmission::LabelGated`];
/// - `needs: <root>` with the exact live-open condition of that root's read;
/// - `needs: [<root>, <scope>]` with the exact full or docs condition over the
///   change-scope mode;
/// - `needs: [<root>, <scope>, <sibling>...]` with the exact full condition,
///   under the rule on `scope_gated_siblings`.
///
/// Every other shape refuses.
pub(super) fn pr_emission_job(workflow: &Value, id: &str) -> Result<PrEmission, OrbitError> {
    let job = &workflow["jobs"][id];
    if job.get("uses").is_some() {
        return Err(unreadable("reusable emission job"));
    }
    match (job.get("needs"), job.get("if")) {
        (None, None) => Ok(PrEmission::Guaranteed),
        (None, Some(condition)) if condition == "${{ github.event_name == 'pull_request' }}" => {
            Ok(PrEmission::Guaranteed)
        }
        (None, Some(condition)) if condition.as_str().is_some_and(label_gated_condition) => {
            Ok(PrEmission::LabelGated)
        }
        (Some(Value::String(root)), Some(condition)) => {
            let open = live_open(root, live_state(workflow, root)?);
            if condition.as_str() != Some(format!("${{{{ {open} }}}}").as_str()) {
                return Err(unreadable("unsupported emission condition"));
            }
            Ok(PrEmission::Guaranteed)
        }
        // A job narrowed by the change-scope gate still reports on every PR:
        // the scope job never fails and every mode it can output either runs
        // the job or skips it under its unchanged name.
        (Some(Value::Array(needs)), Some(condition)) => {
            let [Value::String(root), Value::String(scope), siblings @ ..] = needs.as_slice()
            else {
                return Err(unreadable("unsupported emission dependencies"));
            };
            if siblings.len() > MAX_SIBLING_NEEDS {
                return Err(unreadable("unsupported emission dependencies"));
            }
            let open = live_open(root, live_state(workflow, root)?);
            let mode = format!("needs.{scope}.outputs.mode");
            let full = format!("${{{{ {open} && {mode} != 'docs' && {mode} != 'skip' }}}}");
            let docs = format!("${{{{ {open} && {mode} == 'docs' }}}}");
            if !matches!(condition.as_str(), Some(c) if c == full || c == docs) {
                return Err(unreadable("unsupported emission condition"));
            }
            if !siblings.is_empty()
                && !(condition == full.as_str()
                    && scope_gated_siblings(workflow, id, root, scope, siblings, &full))
            {
                return Err(unreadable("unsupported emission dependencies"));
            }
            change_scope(workflow, root, scope, &open)?;
            Ok(PrEmission::Guaranteed)
        }
        _ => Err(unreadable("conditional emission is unsupported")),
    }
}

/// Whether every extra `needs` entry of scope-gated job `id` is a distinct
/// other job of this workflow in the plain two-need full form: not reusable,
/// `needs` exactly `[root, scope]` and `if` exactly `full`, the dependent's own
/// condition. An unknown job, the job itself, a repeated entry, the docs-form
/// job, a job of any other admitted shape and a job that itself waits for
/// siblings all fail, so the form never chains.
///
/// Why waiting for such a sibling keeps the dependent reporting on every open
/// PR: its condition carries `!cancelled()`, so the provider evaluates it even
/// when a sibling failed, and the job then runs and reports under its
/// unchanged name. When the scope mode skips the sibling, the identical
/// condition skips the dependent under its unchanged name. Either way the
/// outcome is the one the two-need form already guarantees.
fn scope_gated_siblings(
    workflow: &Value,
    id: &str,
    root: &str,
    scope: &str,
    siblings: &[Value],
    full: &str,
) -> bool {
    let plain = serde_json::json!([root, scope]);
    siblings.iter().enumerate().all(|(index, sibling)| {
        let Some(sibling_id) = sibling.as_str() else {
            return false;
        };
        let job = &workflow["jobs"][sibling_id];
        sibling_id != id
            && !siblings[..index].contains(sibling)
            && job.get("uses").is_none()
            && job.get("needs") == Some(&plain)
            && job.get("if").and_then(Value::as_str) == Some(full)
    })
}

/// Every output an open PR can produce must admit the dependent job. In the
/// fail-soft form this includes unknown, never a fabricated live open state.
fn live_open(root: &str, read: LiveStateRead) -> String {
    let state = format!("needs.{root}.outputs.state");
    let admitted = match read {
        LiveStateRead::Strict => format!("{state} == 'open'"),
        LiveStateRead::FailSoft => format!("({state} == 'open' || {state} == 'unknown')"),
    };
    format!("!cancelled() && (github.event_name != 'pull_request' || {admitted})")
}

fn live_state(workflow: &Value, root: &str) -> Result<LiveStateRead, OrbitError> {
    let state = &workflow["jobs"][root];
    if state.get("needs").is_some()
        || state["if"] != "${{ github.event_name == 'pull_request' }}"
        || state.get("continue-on-error").is_some()
    {
        return Err(unreadable("unsupported live-state dependency"));
    }
    let steps = state["steps"]
        .as_array()
        .filter(|steps| steps.len() == 1)
        .ok_or_else(|| unreadable("live-state projection steps"))?;
    let step = &steps[0];
    let step_id = step["id"]
        .as_str()
        .ok_or_else(|| unreadable("live-state output identity"))?;
    let command = step["run"]
        .as_str()
        .ok_or_else(|| unreadable("live-state source read"))?;
    let read = if fail_soft_pr_read(command) {
        LiveStateRead::FailSoft
    } else if projected_api_read(command) && command.trim().starts_with("gh api --method GET 'repos/{owner}/{repo}/pulls/${{ github.event.pull_request.number }}' --jq '") {
        LiveStateRead::Strict
    } else {
        return Err(unreadable("live-state read does not name this PR"));
    };
    let mut outputs =
        serde_json::json!({"state":format!("${{{{ steps.{step_id}.outputs.state }}}}")});
    match read {
        LiveStateRead::Strict => {}
        LiveStateRead::FailSoft => {
            outputs["changed_files"] =
                Value::String(format!("${{{{ steps.{step_id}.outputs.changed_files }}}}"));
        }
    }
    if state["outputs"] != outputs
        || step.get("if").is_some()
        || step.get("continue-on-error").is_some()
    {
        return Err(unreadable("live-state output binding"));
    }
    let name = step["name"]
        .as_str()
        .ok_or_else(|| unreadable("live-state step name"))?;
    api_step(workflow, root, name)?;
    Ok(read)
}

/// The exact `Change scope` job (scripts/ci-change-scope.sh): one checkout and
/// one classification step whose only output is `mode`. `continue-on-error`
/// keeps a failing or timed-out classifier from failing its dependents, which
/// then see an empty mode and run in full. On a PR the mode is `full`, `docs`
/// or `affected:<crates>` (which runs every job on fewer tests); whatever the
/// script prints, a dependent either runs or skips, so the script's contents
/// never decide emission. Any other key, step, binding or condition refuses.
fn change_scope(workflow: &Value, root: &str, scope: &str, open: &str) -> Result<(), OrbitError> {
    let job = workflow["jobs"][scope]
        .as_object()
        .ok_or_else(|| unreadable("change-scope job"))?;
    if job.keys().any(|key| {
        !matches!(
            key.as_str(),
            "needs"
                | "if"
                | "name"
                | "runs-on"
                | "timeout-minutes"
                | "continue-on-error"
                | "permissions"
                | "outputs"
                | "steps"
        )
    }) || job.get("needs") != Some(&Value::String(root.into()))
        || job.get("if").and_then(Value::as_str) != Some(format!("${{{{ {open} }}}}").as_str())
        || job.get("continue-on-error") != Some(&Value::Bool(true))
        || !matches!(
            job.get("runs-on").and_then(Value::as_str),
            Some("ubuntu-latest" | "ubuntu-22.04" | "ubuntu-24.04")
        )
        || !job.get("timeout-minutes").is_some_and(Value::is_u64)
    {
        return Err(unreadable("unsupported change-scope job"));
    }
    let Some([checkout, classify]) = job["steps"].as_array().map(Vec::as_slice) else {
        return Err(unreadable("change-scope steps"));
    };
    let pinned = checkout["uses"]
        .as_str()
        .and_then(|uses| uses.strip_prefix("actions/checkout@"))
        .is_some_and(|pin| pin.len() == 40 && pin.bytes().all(|b| b.is_ascii_hexdigit()));
    // The classifier authenticates with its own GH_TOKEN env binding, never
    // with credentials persisted in the working copy, so the hardened
    // checkout that leaves no job token behind is admitted beside the legacy
    // token-only form. Any other key or value still refuses.
    let admitted_with = [
        serde_json::json!({"token":"${{ secrets.GITHUB_TOKEN }}"}),
        serde_json::json!({"token":"${{ secrets.GITHUB_TOKEN }}","persist-credentials":false}),
    ];
    if !pinned
        || checkout.as_object().map(serde_json::Map::len) != Some(2)
        || !admitted_with.contains(&checkout["with"])
    {
        return Err(unreadable("change-scope checkout"));
    }
    let step_id = classify["id"]
        .as_str()
        .ok_or_else(|| unreadable("change-scope output identity"))?;
    let mut env = serde_json::json!({
        (env_vars::GH_TOKEN): "${{ github.token }}",
        "GH_REPO": "${{ github.repository }}",
        "EVENT": "${{ github.event_name }}",
        "PR": "${{ github.event.pull_request.number }}",
        "SHA": "${{ github.sha }}",
        "BEFORE": "${{ github.event.before }}",
    });
    // Older workflow revisions fetch their own count. The reused form must
    // bind to this same live read, never an event's stale changed_files count.
    if classify["env"].get("PR_CHANGED_FILES").is_some() {
        env["PR_CHANGED_FILES"] =
            Value::String(format!("${{{{ needs.{root}.outputs.changed_files }}}}"));
    }
    if job["outputs"]
        != serde_json::json!({"mode":format!("${{{{ steps.{step_id}.outputs.mode }}}}")})
        || classify.as_object().map(serde_json::Map::len) != Some(4)
        || !classify["name"].is_string()
        || classify["run"] != "scripts/ci-change-scope.sh"
        || classify["env"] != env
    {
        return Err(unreadable("change-scope classification binding"));
    }
    Ok(())
}
