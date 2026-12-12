//! `script` acts (operator acts §4.3): one run of a granted workspace script
//! that the operator approves with a decision option.
//!
//! The raise checks the act as the script step would admit it, short of the
//! grant: the script is in the catalogue, its input passes the manifest's
//! input schema and renders its arguments, its granted interpreter has not
//! changed and this host has the script profile. A missing, stale or short
//! grant does not refuse the raise; the card shows it, and the operator's
//! "Grant and run" writes the grant through the same function a
//! `script_grant` answer uses before the run starts.
//!
//! The approval starts one run of the shipped [`DECISION_ACT_JOB`], keyed by
//! the request and the act's digest, so the run is bound to the act the
//! moment it is admitted and a run submitted by hand matches no act. Its one
//! step takes only the request id: it loads the approved act, checks it
//! against its digest and the script's bytes, runs the script through the
//! script step's executor unchanged, and records the run id and the
//! script's output, or the step's code, on the act's row.
//!
//! A `free_form` act (`line.rs`) starts the same job the same way. Its step
//! loads the line in place of a script and hands it to the unconfined run
//! that only an approved line reaches.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_engine::activity_job::{ScriptSnapshot, render_script_args};
use orbit_engine::{ScriptActEnd, ScriptActLoaded, ScriptActRefusal, ScriptStepLine};
use orbit_types::task::{
    ACT_ALLOW_ACTOR, ActAllowCitation, DecisionAct, DecisionActRow, DecisionActState,
    DecisionRequest, FreeFormAct, ScriptAct,
};
use orbit_types::workflow::JobRunTrigger;
use orbit_types::workflow::activity_job::{
    DECISION_ACT_JOB, DECISION_ACT_REF_PREFIX, DECISION_ACT_REQUEST_KEY, ScriptGrant,
    ScriptGrantCapabilities, ScriptHostRole, script_grant_diff, script_refusal,
};
use serde_json::{Value, json};

use super::grant_request::{short, write_requested_grant};
use super::step::{
    Refusal, admitted_input, admitted_interpreter, check_requests_within_grant,
    script_sandbox_report, workspace_script_snapshot,
};
use crate::OrbitRuntime;
use crate::app::task::{self, ActFailure};
use crate::runtime::Stored;

/// Where a script's grant stands against the bytes an act would run.
enum GrantStanding {
    /// Granted at these bytes, for everything the manifest asks.
    Granted(ScriptGrant),
    /// No grant, or none this host can verify.
    Missing(String),
    /// The grant's expiry has passed.
    Expired(ScriptGrant),
    /// Granted for other bytes.
    Stale(ScriptGrant),
    /// Granted at these bytes, for less than the manifest asks.
    Short(ScriptGrant, String),
}

impl GrantStanding {
    fn of(rt: &Stored, snapshot: &ScriptSnapshot) -> Self {
        let name = &snapshot.asset.name;
        let grant = match rt.verified_script_grant(name) {
            Ok(Some(grant)) => grant,
            Ok(None) => {
                return Self::Missing(format!("script `{name}` is not granted on this host"));
            }
            Err(error) => {
                return Self::Missing(format!("script `{name}` has no usable grant: {error}"));
            }
        };
        let expired = grant.expires_at.as_deref().is_some_and(|at| {
            chrono::DateTime::parse_from_rfc3339(at).map_or(true, |at| at <= chrono::Utc::now())
        });
        if expired {
            return Self::Expired(grant);
        }
        if grant.digest != snapshot.asset.digest {
            return Self::Stale(grant);
        }
        if let Err(refusal) = check_requests_within_grant(snapshot, &grant) {
            return Self::Short(grant, refusal.message);
        }
        Self::Granted(grant)
    }

    fn state(&self) -> &'static str {
        match self {
            Self::Granted(_) => "granted",
            Self::Missing(_) => "missing",
            Self::Expired(_) => "expired",
            Self::Stale(_) => "stale",
            Self::Short(..) => "short",
        }
    }

    fn grant(&self) -> Option<&ScriptGrant> {
        match self {
            Self::Granted(grant)
            | Self::Expired(grant)
            | Self::Stale(grant)
            | Self::Short(grant, _) => Some(grant),
            Self::Missing(_) => None,
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Granted(grant) => format!("granted at digest {}", short(&grant.digest)),
            Self::Missing(detail) | Self::Short(_, detail) => detail.clone(),
            Self::Expired(grant) => format!(
                "grant {} expired at {}",
                grant.grant_id,
                grant.expires_at.as_deref().unwrap_or_default()
            ),
            Self::Stale(grant) => format!(
                "the script changed since it was granted (granted digest {})",
                short(&grant.digest)
            ),
        }
    }

    /// What "Grant and run" writes: everything the manifest asks, for the
    /// host role the grant already had.
    fn requested(&self, snapshot: &ScriptSnapshot) -> ScriptGrantCapabilities {
        let host_role = self
            .grant()
            .map_or(ScriptHostRole::Owner, |grant| grant.host_role);
        ScriptGrantCapabilities::requested_by(&snapshot.asset.spec, host_role)
    }
}

/// The run an approval starts for its `script` or `free_form` act: the
/// shipped job, its input and the durable action key that binds the run to
/// the act.
pub(crate) struct ScriptActStart {
    pub(crate) job: &'static str,
    pub(crate) input: Value,
    pub(crate) key: String,
    pub(crate) trigger: JobRunTrigger,
}

impl ScriptActStart {
    /// The one run of the shipped act job that the approval of
    /// `request_id` starts for its act of `digest`, pressed `via` a
    /// surface.
    pub(super) fn of(request_id: &str, digest: &str, via: &str) -> Self {
        Self {
            job: DECISION_ACT_JOB,
            input: json!({ DECISION_ACT_REQUEST_KEY: request_id }),
            key: script_act_key(request_id, digest),
            trigger: if via == "dashboard" {
                JobRunTrigger::dashboard()
            } else {
                JobRunTrigger::cli()
            },
        }
    }
}

/// An approved `script` or `free_form` act, with the request that holds
/// it.
struct ApprovedScriptAct {
    /// The task holding the request.
    task_id: String,
    request: DecisionRequest,
    /// The act that runs as its own run: a script or a line.
    act: DecisionAct,
    /// Who approved it.
    approver: String,
    /// The entry and words, when a pre-approved line settled the request.
    allowed: Option<ActAllowCitation>,
    /// The act's row as the request records it.
    state: Option<DecisionActState>,
}

/// The durable action key that binds the run an approval starts to the
/// act: one run per request and act.
pub(super) fn script_act_key(request_id: &str, digest: &str) -> String {
    format!("{DECISION_ACT_REF_PREFIX}{request_id}:{digest}")
}

fn refusal_text(refusal: Refusal) -> String {
    format!("{}: {}", refusal.code, refusal.message)
}

/// Check a proposed `script` act at the raise and return the script's
/// content digest and whether approval would write a grant.
pub(crate) fn check_script_act(
    rt: &Stored,
    script: &str,
    input: &Value,
) -> Result<(String, bool), String> {
    let catalog = rt
        .base()
        .v2_script_catalog()
        .map_err(|error| format!("{}: {error}", script_refusal::MANIFEST_INVALID))?;
    if let Some(reason) = catalog.unavailable_script(script) {
        return Err(format!(
            "{}: script `{script}` cannot be loaded: {reason}",
            script_refusal::MANIFEST_INVALID
        ));
    }
    if catalog.get(script).is_none() {
        return Err(format!(
            "no script named `{script}` in this workspace's catalogue"
        ));
    }
    let snapshot = workspace_script_snapshot(rt.base(), script).map_err(refusal_text)?;
    admitted_input(&snapshot, input).map_err(refusal_text)?;
    render_script_args(&snapshot.asset.spec.args, input)
        .map_err(|error| format!("{}: {error}", script_refusal::INPUT_INVALID))?;
    // A grant at these bytes binds the interpreter it resolved; one that
    // now resolves elsewhere refuses the step, so it refuses the raise.
    let standing = GrantStanding::of(rt, &snapshot);
    if let GrantStanding::Granted(grant) | GrantStanding::Short(grant, _) = &standing {
        admitted_interpreter(&snapshot, grant).map_err(refusal_text)?;
    }
    let sandbox = script_sandbox_report(rt.base());
    if sandbox.strict_refuses {
        return Err(format!(
            "{}: machine.worker_containment is strict, which refuses every script step on this host",
            script_refusal::SANDBOX_UNAVAILABLE
        ));
    }
    sandbox.profile.map_err(|reason| {
        format!(
            "{}: the script profile cannot run on this host: {reason}",
            script_refusal::SANDBOX_UNAVAILABLE
        )
    })?;
    Ok((
        snapshot.asset.digest,
        !matches!(standing, GrantStanding::Granted(_)),
    ))
}

fn check_grant_offer(act: &ScriptAct, standing: &GrantStanding) -> Result<(), ActFailure> {
    let needs_grant = !matches!(standing, GrantStanding::Granted(_));
    if act.grant_and_run != needs_grant {
        return Err(ActFailure {
            code: script_refusal::GRANT_CHANGED.into(),
            message: format!(
                "the grant for script `{}` changed since the request was raised. Raise a new request",
                act.script
            ),
        });
    }
    Ok(())
}

/// The card an open request shows for `act`.
pub(crate) fn script_act_card(rt: &Stored, act: &ScriptAct) -> Value {
    let snapshot = match workspace_script_snapshot(rt.base(), &act.script) {
        Ok(snapshot) => snapshot,
        Err(refusal) => {
            return json!({
                "kind": "script",
                "script": act.script,
                "input": act.input,
                "unavailable": { "code": refusal.code, "message": refusal.message },
            });
        }
    };
    let asset = &snapshot.asset;
    let standing = GrantStanding::of(rt, &snapshot);
    let bytes_changed = asset.digest != act.script_digest;
    if !bytes_changed && let Err(failure) = check_grant_offer(act, &standing) {
        return json!({
            "kind": "script",
            "script": act.script,
            "input": act.input,
            "unavailable": { "code": failure.code, "message": failure.message },
        });
    }
    let grant_and_run = !bytes_changed && act.grant_and_run;
    let grant = standing.grant();
    let args = match render_script_args(&asset.spec.args, &act.input) {
        Ok(args) => json!(args),
        Err(error) => json!({ "error": error.to_string() }),
    };
    let mut card = json!({
        "kind": "script",
        "script": act.script,
        "description": asset.spec.description,
        "entry": asset.spec.entry,
        "digest": asset.digest,
        "approved_digest": act.script_digest,
        "bytes_changed": bytes_changed,
        "grant": {
            "state": standing.state(),
            "detail": standing.detail(),
            "grant_id": grant.map(|grant| grant.grant_id.as_str()),
            "grantor": grant.map(|grant| grant.grantor.as_str()),
            "granted_at": grant.map(|grant| grant.granted_at.as_str()),
            "provenance": grant.map(|grant| grant.provenance.as_str()),
        },
        "granted": grant.map(ScriptGrantCapabilities::of_grant),
        "requested": standing.requested(&snapshot),
        "input": act.input,
        "args": args,
        "grant_and_run": grant_and_run,
    });
    if grant_and_run && let Some(shown) = card.as_object_mut() {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let granted = grant
            .and_then(|_| rt.granted_script_bytes(&act.script).ok().flatten())
            .map(|bytes| (text(&bytes.manifest), text(&bytes.entry)));
        let (diff, truncated) = script_grant_diff(
            &format!(".orbit/resources/scripts/{}.yaml", act.script),
            granted.as_ref().map(|(manifest, _)| manifest.as_str()),
            &text(&snapshot.manifest_bytes),
            &asset.spec.entry,
            granted.as_ref().map(|(_, entry)| entry.as_str()),
            &text(&snapshot.entry_bytes),
        );
        shown.insert("diff".to_string(), json!(diff));
        shown.insert("diff_truncated".to_string(), json!(truncated));
    }
    card
}

/// Phase 2 of the approval of `request_id`, for its `script` act, up to the
/// run's submission. Refuses `grant_stale`, running nothing, when the
/// script's bytes are no longer the ones the act was raised for. Writes the
/// grant first when the card offered "Grant and run", with `approver` as
/// grantor, then returns the run to start.
pub(crate) fn prepare_script_act(
    rt: &Stored,
    request_id: &str,
    act: &ScriptAct,
    approver: &str,
    via: &str,
) -> Result<ScriptActStart, ActFailure> {
    let failure = |code: &str, message: String| ActFailure {
        code: code.to_string(),
        message,
    };
    let snapshot = workspace_script_snapshot(rt.base(), &act.script)
        .map_err(|refusal| failure(refusal.code, refusal.message))?;
    if snapshot.asset.digest != act.script_digest {
        return Err(failure(
            script_refusal::GRANT_STALE,
            format!(
                "script `{}` changed since the act was raised (raised digest {}, current digest {}); nothing was run",
                act.script,
                short(&act.script_digest),
                short(&snapshot.asset.digest)
            ),
        ));
    }
    let standing = GrantStanding::of(rt, &snapshot);
    check_grant_offer(act, &standing)?;
    if act.grant_and_run {
        write_requested_grant(
            rt,
            &act.script,
            &act.script_digest,
            &standing.requested(&snapshot),
            approver,
            via,
        )
        .map_err(ActFailure::of_error)?;
    }
    Ok(ScriptActStart::of(request_id, &act.digest, via))
}

/// The pre-approved entry's record of a line `act:allow` settled, checked
/// against the line: its words are the line's own, read again here, so a
/// record that names other words runs nothing. Any other approver's line
/// has no record and runs through the shell.
fn allowed_line(
    request_id: &str,
    act: &FreeFormAct,
    approver: &str,
    allowed: Option<ActAllowCitation>,
) -> Result<Option<ActAllowCitation>, String> {
    if approver != ACT_ALLOW_ACTOR {
        return Ok(None);
    }
    let allowed = allowed.ok_or_else(|| {
        format!(
            "decision request `{request_id}` was settled by `{ACT_ALLOW_ACTOR}` with no entry recorded"
        )
    })?;
    let words = orbit_config::read_plain_words(&act.command).map_err(|_| {
        format!("the line of decision request `{request_id}` is not plain, so no entry can run it")
    })?;
    if words != allowed.words || allowed.line != act.command {
        return Err(format!(
            "the words recorded for decision request `{request_id}` are not its line's"
        ));
    }
    Ok(Some(allowed))
}

/// The approved `script` or `free_form` act of `request_id` whose approval
/// started `run_id`, from `found`, the lookup of that request.
fn approved_script_act(
    rt: &Stored,
    run_id: &str,
    request_id: &str,
    found: Result<Option<(String, DecisionRequest)>, OrbitError>,
) -> Result<ApprovedScriptAct, String> {
    let (task_id, request) = found
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("no decision request `{request_id}` in this workspace"))?;
    let resolution = request
        .resolution
        .as_ref()
        .ok_or_else(|| format!("decision request `{request_id}` is not approved"))?;
    let act = request
        .answer(&resolution.answer_id)
        .and_then(|answer| answer.acts.iter().find(|act| act.runs_after_press()))
        .cloned()
        .ok_or_else(|| {
            format!(
                "the approved answer of decision request `{request_id}` carries no script or free_form act"
            )
        })?;
    let bound = rt
        .stores()
        .jobs()
        .automation_job_for_key(&script_act_key(request_id, act.digest()))
        .map_err(|error| error.to_string())?;
    if bound.as_deref() != Some(run_id) {
        return Err(format!(
            "run `{run_id}` was not started by the approval of decision request `{request_id}`"
        ));
    }
    let state = resolution
        .act_apply
        .as_ref()
        .and_then(|apply| apply.rows.iter().find(|row| row.digest == act.digest()))
        .map(|row| row.state);
    let approver = resolution.answered_by.clone();
    let allowed = resolution.allowed.clone();
    Ok(ApprovedScriptAct {
        task_id,
        request,
        act,
        approver,
        allowed,
        state,
    })
}

/// The act `run_id` runs, for its step, from `found`, the lookup of
/// `request_id`: refused, with nothing run, when the run was not started by
/// the approval, the act was already recorded or no longer matches its
/// digest, or a script's bytes changed since the raise.
pub(crate) fn load_script_act(
    rt: &Stored,
    run_id: &str,
    request_id: &str,
    found: Result<Option<(String, DecisionRequest)>, OrbitError>,
) -> Result<ScriptActLoaded, ScriptActRefusal> {
    let unavailable = |message: String, script: Option<&str>| ScriptActRefusal {
        code: script_refusal::ACT_UNAVAILABLE,
        message: format!("{message}; nothing was run"),
        script: script.map(str::to_string),
    };
    let ApprovedScriptAct {
        act,
        approver,
        allowed,
        state,
        ..
    } = approved_script_act(rt, run_id, request_id, found)
        .map_err(|message| unavailable(message, None))?;
    let script = match &act {
        DecisionAct::Script(act) => Some(act.script.as_str()),
        DecisionAct::Orbit(_) | DecisionAct::FreeForm(_) => None,
    };
    let kind = act.target();
    if state.is_some_and(|state| {
        !matches!(state, DecisionActState::Pending | DecisionActState::Unknown)
    }) {
        return Err(unavailable(
            format!("the `{kind}` act of decision request `{request_id}` was already recorded"),
            script,
        ));
    }
    let digest = match &act {
        DecisionAct::Script(act) => task::script_act_digest(
            &act.script,
            &act.script_digest,
            &act.input,
            act.grant_and_run,
        ),
        DecisionAct::FreeForm(act) => task::free_form_act_digest(
            &act.command,
            &act.cwd,
            act.timeout_seconds,
            &act.env,
            act.at_head.as_deref(),
        ),
        DecisionAct::Orbit(act) => act.digest.clone(),
    };
    if digest != act.digest() {
        return Err(unavailable(
            format!(
                "the `{kind}` act of decision request `{request_id}` does not match its digest"
            ),
            script,
        ));
    }
    let act = match act {
        DecisionAct::Script(act) => act,
        DecisionAct::FreeForm(act) => {
            let allowed = allowed_line(request_id, &act, &approver, allowed)
                .map_err(|message| unavailable(message, None))?;
            return Ok(ScriptActLoaded::Line(ScriptStepLine {
                request_id: request_id.to_string(),
                digest: act.digest,
                command: act.command,
                cwd: act.cwd,
                timeout_seconds: allowed
                    .as_ref()
                    .map_or(act.timeout_seconds, |allowed| allowed.timeout_seconds),
                env: act.env,
                at_head: act.at_head,
                grantor: approver,
                allowed,
            }));
        }
        DecisionAct::Orbit(_) => {
            return Err(unavailable(
                format!("decision request `{request_id}` carries no act that runs as a run"),
                None,
            ));
        }
    };
    let snapshot =
        workspace_script_snapshot(rt.base(), &act.script).map_err(|refusal| ScriptActRefusal {
            code: refusal.code,
            message: refusal.message,
            script: Some(act.script.clone()),
        })?;
    if snapshot.asset.digest != act.script_digest {
        return Err(ScriptActRefusal {
            code: script_refusal::GRANT_STALE,
            message: format!(
                "script `{}` changed since the act was approved (approved digest {}, current digest {}); nothing was run",
                act.script,
                short(&act.script_digest),
                short(&snapshot.asset.digest)
            ),
            script: Some(act.script.clone()),
        });
    }
    Ok(ScriptActLoaded::Script {
        script: act.script,
        input: act.input,
    })
}

/// Record how `run_id` ended on its act's row. A run no approval started
/// records nothing.
pub(crate) fn record_script_act(
    rt: &OrbitRuntime,
    run_id: &str,
    request_id: &str,
    end: &ScriptActEnd,
) {
    let found = task::find_decision_request(rt, request_id, None, false);
    let approved = match approved_script_act(rt.stored(), run_id, request_id, found) {
        Ok(found) => found,
        Err(why) => {
            tracing::warn!(
                run = %run_id,
                request = %request_id,
                "the act's outcome was not recorded: {why}"
            );
            return;
        }
    };
    let mut row = DecisionActRow::pending(&approved.act);
    row.run_id = Some(run_id.to_string());
    row.finished_at = Some(chrono::Utc::now());
    match end {
        ScriptActEnd::Applied { output } => {
            row.state = DecisionActState::Applied;
            row.output = Some(output.clone());
        }
        ScriptActEnd::Failed {
            code,
            message,
            output,
        } => {
            row.state = DecisionActState::Failed;
            row.code = Some(code.clone());
            row.message = Some(redact_sensitive_env_text(message));
            row.output = output.clone();
        }
    }
    if let Err(error) = task::record_act_row(rt.stored(), &approved.task_id, &approved.request, row)
    {
        tracing::warn!(
            run = %run_id,
            request = %request_id,
            "the act's outcome could not be recorded: {error}"
        );
        return;
    }
    task::complete_when_every_act_applied(rt, &approved.task_id, request_id);
}
