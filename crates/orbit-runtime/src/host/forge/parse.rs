use orbit_types::workflow::RequiredGate;

use super::*;

/// Where one required gate stands on the head, from best to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum GateStanding {
    Passed,
    Inconclusive,
    Unreported,
    Pending,
    Failed,
}

pub(super) fn has_state(entry: &Value, state: &str) -> bool {
    entry
        .get("state")
        .and_then(Value::as_str)
        .is_some_and(|reported| reported.eq_ignore_ascii_case(state))
}

/// An entry missing a number, head branch or author cannot be matched safely,
/// so it is skipped rather than guessed at.
pub(super) fn pull_request_from_json(entry: &Value) -> Option<ForgePullRequest> {
    Some(ForgePullRequest {
        number: entry.get("number")?.as_u64()?,
        head_branch: entry.get("headRefName")?.as_str()?.to_string(),
        body: entry
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        author: entry.pointer("/author/login")?.as_str()?.to_string(),
    })
}

/// A merged entry also needs the branch it merged into and its merge commit;
/// without them it cannot prove where the task's work landed.
pub(super) fn merged_pull_request_from_json(entry: &Value) -> Option<MergedPullRequest> {
    if !has_state(entry, "merged") {
        return None;
    }
    let non_empty = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let commit = |value: Option<&Value>| non_empty(value).filter(|sha| is_full_commit_id(sha));
    Some(MergedPullRequest {
        pull: pull_request_from_json(entry)?,
        url: non_empty(entry.get("url"))?,
        base_branch: non_empty(entry.get("baseRefName"))?,
        head_sha: commit(entry.get("headRefOid"))?,
        merge_commit: commit(entry.pointer("/mergeCommit/oid"))?,
        merged_at: entry.get("mergedAt")?.as_str()?.parse().ok()?,
    })
}

/// The identity fields of an open or merged entry. An entry missing its
/// number, URL, head branch, full head commit or base branch identifies
/// nothing, so it is refused rather than guessed at.
pub(super) fn pull_request_identity_from_json(
    entry: &Value,
    merged: bool,
) -> Option<PullRequestIdentity> {
    let non_empty = |name: &str| {
        entry
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(PullRequestIdentity {
        number: entry.get("number")?.as_u64()?,
        url: non_empty("url")?,
        head_branch: non_empty("headRefName")?,
        head_sha: non_empty("headRefOid").filter(|sha| is_full_commit_id(sha))?,
        base_branch: non_empty("baseRefName")?,
        merged,
    })
}

pub(super) fn open_pull_request_document(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Option<Value>, OrbitError> {
    let pull = pull_request_document(env, repo_root, number)?;
    Ok(has_state(&pull, "open").then_some(pull))
}

pub(super) fn pull_request_document(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Value, OrbitError> {
    let stdout = task_forge_gh_request(
        env,
        orbit_tools::github_cli::pull_request_blockers_request(number),
        repo_root,
        "gh api graphql",
    )?;
    let answer = orbit_tools::github_cli::parse_gh_json(&stdout, "gh api graphql")?;
    let Some(pull) = answer
        .pointer("/data/repository/pullRequest")
        .filter(|pull| !pull.is_null())
        .cloned()
    else {
        return Err(OrbitError::Execution(format!(
            "gh api graphql found no pull request #{number}"
        )));
    };
    Ok(pull)
}

/// Blockers of open pull request `number` with known mergeability, beside
/// the document they were read from. Unknown mergeability is its own answer:
/// callers that merge or defer must not treat it as a conflict, a clean
/// merge, or an unreadable rollup. Check reads use
/// `pull_request_required_checks` instead.
pub(super) fn known_mergeability_blockers(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Option<(Value, PullRequestBlockers)>, OrbitError> {
    let Some(pull) = open_pull_request_document(env, repo_root, number)? else {
        return Ok(None);
    };
    match pull.get("mergeable").and_then(Value::as_str) {
        Some("UNKNOWN") => return Err(OrbitError::PullRequestMergeabilityUnknown { number }),
        Some("MERGEABLE" | "CONFLICTING") => {}
        _ => return Err(unreadable_pull_request_blockers(number)),
    }
    let mut blockers = pull_request_blockers_from_json(number, &pull)
        .ok_or_else(|| unreadable_pull_request_blockers(number))?;
    populate_requires_status_checks(env, repo_root, &pull, &mut blockers);
    Ok(Some((pull, blockers)))
}

pub(super) fn unreadable_pull_request_blockers(number: u64) -> OrbitError {
    OrbitError::Execution(format!(
        "gh api graphql did not report the author, head, mergeability and complete \
         required checks of pull request #{number}"
    ))
}

/// Read a GraphQL pull request answer's required checks. `conflicting` is
/// true only for `CONFLICTING`; `UNKNOWN` and any other spelling are not a
/// conflict, and a missing mergeability field does not hide the checks. A
/// head the rollup does not describe, or a truncated rollup, cannot be
/// judged, so neither is reported as no blocker; nor is an empty head SHA
/// or an omitted rollup, while an explicit `null` rollup reports no checks.
/// A required context without a usable name or context is kept as
/// `unnamed check`. Every context must say
/// whether it is required: an unreadable flag cannot prove a failed or
/// unfinished check optional.
pub(super) fn pull_request_blockers_from_json(
    number: u64,
    pull: &Value,
) -> Option<PullRequestBlockers> {
    let rollup = rollup::head_rollup(pull)?;
    let head_sha = rollup.head_sha.to_string();
    let conflicting = pull.get("mergeable").and_then(Value::as_str) == Some("CONFLICTING");
    let mut failed_required_checks = Vec::new();
    let mut pending_required_checks = Vec::new();
    let mut passed_required_checks = Vec::new();
    let mut inconclusive_required_checks = Vec::new();
    for check in rollup.required_checks()? {
        let name = check.name.unwrap_or("unnamed check").to_string();
        match check.state {
            Some(CheckState::Failed) => failed_required_checks.push(name),
            Some(CheckState::Passed) => {
                if check.owed_state != Some(CheckState::Passed) {
                    inconclusive_required_checks.push(name.clone());
                }
                passed_required_checks.push(name);
            }
            Some(CheckState::Pending) | None => pending_required_checks.push(name),
        }
    }
    let requires_status_checks = if !failed_required_checks.is_empty()
        || !pending_required_checks.is_empty()
        || !passed_required_checks.is_empty()
        || classic_branch_protection_requires_checks(pull) == Some(true)
    {
        Some(true)
    } else {
        None
    };
    let mut unreported_required_checks = classic_required_contexts(pull);
    unreported_required_checks.retain(|configured| {
        ![
            &failed_required_checks,
            &pending_required_checks,
            &passed_required_checks,
        ]
        .into_iter()
        .any(|observed| observed.contains(configured))
    });
    Some(PullRequestBlockers {
        pull: ForgePullRequest {
            number,
            head_branch: pull.get("headRefName")?.as_str()?.to_string(),
            body: pull
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            author: pull.pointer("/author/login")?.as_str()?.to_string(),
        },
        head_sha,
        conflicting,
        failed_required_checks,
        pending_required_checks,
        passed_required_checks,
        inconclusive_required_checks,
        unreported_required_checks,
        requires_status_checks,
        policy_read_failure: None,
        merged_proof_gap: None,
        merge_base: None,
    })
}

/// The check names classic branch protection requires on the base branch. An
/// entry without a readable name is kept under a placeholder that no check
/// reports, so it can never be taken as satisfied.
pub(super) fn classic_required_contexts(pull: &Value) -> Vec<String> {
    let Some(checks) = pull
        .pointer("/baseRef/branchProtectionRule/requiredStatusChecks")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    checks
        .iter()
        .map(|check| {
            check
                .get("context")
                .and_then(Value::as_str)
                .unwrap_or("unnamed required check")
                .to_string()
        })
        .collect()
}

pub(super) fn classic_branch_protection_requires_checks(pull: &Value) -> Option<bool> {
    let base_ref = pull.get("baseRef").filter(|value| !value.is_null())?;
    let rule = base_ref.get("branchProtectionRule")?;
    if rule.is_null() {
        return Some(false);
    }
    let checks = rule.get("requiredStatusChecks")?.as_array()?;
    Some(!checks.is_empty())
}

/// The gates rulesets require on the base branch, with their pinned app, as a
/// pull request answer's `baseRef.rules` lists them. `None` when the answer
/// does not name them all: the rules are omitted, truncated or unreadable, an
/// `integrationId` is unreadable, or a rule requires a workflow, whose checks
/// have no name here until they report. An absent, `null` or `-1`
/// `integrationId` accepts any source.
pub(super) fn graphql_ruleset_required_gates(pull: &Value) -> Option<Vec<RequiredGate>> {
    let rules = pull.pointer("/baseRef/rules")?;
    if rules.pointer("/pageInfo/hasNextPage")?.as_bool()? {
        return None;
    }
    let mut configured = Vec::new();
    for rule in rules.get("nodes")?.as_array()? {
        match rule.get("type")?.as_str()? {
            "REQUIRED_STATUS_CHECKS" => {
                let checks = rule
                    .pointer("/parameters/requiredStatusChecks")?
                    .as_array()?;
                for check in checks {
                    let context = check.get("context")?.as_str()?.to_owned();
                    let app_id = match check.get("integrationId") {
                        None => None,
                        Some(value) if value.is_null() || value.as_i64() == Some(-1) => None,
                        Some(value) => Some(value.as_u64().filter(|id| *id > 0)?),
                    };
                    configured.push(RequiredGate { context, app_id });
                }
            }
            "WORKFLOWS" | "REQUIRED_WORKFLOW_STATUS_CHECKS" => return None,
            _ => {}
        }
    }
    Some(configured)
}

pub(super) fn ruleset_required_contexts(rules: &Value) -> Option<Vec<String>> {
    let rules = rules.as_array().filter(|rules| rules.len() < 100)?;
    let mut configured = Vec::new();
    for rule in rules {
        if rule.get("type")?.as_str()? == "required_status_checks" {
            let checks = rule
                .pointer("/parameters/required_status_checks")?
                .as_array()?;
            for check in checks {
                configured.push(check.get("context")?.as_str()?.to_owned());
            }
        }
    }
    Some(configured)
}

pub(super) fn populate_requires_status_checks(
    env: &orbit_common::Env,
    repo_root: &Path,
    pull: &Value,
    blockers: &mut PullRequestBlockers,
) {
    // Preserve observed checks, but do not claim a complete policy until every
    // source has been read successfully. An unreadable GraphQL classic rule
    // cannot establish the union, so it stays unknown.
    let observed_requirement = blockers.requires_status_checks.take();
    if classic_branch_protection_requires_checks(pull).is_none() {
        return;
    }
    let Some(base_branch) = pull
        .get("baseRefName")
        .and_then(Value::as_str)
        .filter(|base| !base.is_empty())
    else {
        return;
    };
    let rest_gates = match super::branch_policy::rest_classic_gates(env, repo_root, base_branch) {
        Ok(gates) => gates,
        Err(error) => {
            blockers.policy_read_failure = Some(error);
            return;
        }
    };
    let rules = task_forge_gh_request(
        env,
        orbit_tools::github_cli::branch_protection_rules_request(base_branch),
        repo_root,
        "gh api rules/branches",
    )
    .and_then(|stdout| orbit_tools::github_cli::parse_gh_json(&stdout, "gh api rules/branches"));
    let rules = match rules {
        Ok(rules) => rules,
        Err(error) => {
            blockers.policy_read_failure = Some(error.to_string());
            return;
        }
    };
    // A truncated or unreadable rules page is not an empty policy.
    let Ok(ruleset) = orbit_tools::github_cli::ruleset_required_checks(&rules) else {
        return;
    };
    blockers.merge_base = merge_base(pull, base_branch, &rules, rest_gates.clone());
    let mut gates = classic_required_gates(pull);
    for gate in ruleset.into_iter().chain(rest_gates) {
        if !gates.contains(&gate) {
            gates.push(gate);
        }
    }
    // A base that requires no check, and whose forge flags none required,
    // holds every check the head reports, as landing judges it: an unflagged
    // failed or pending run is not green. A forge-flagged check keeps the
    // unflagged ones beside it optional, as it does in landing. A reported
    // check without a name cannot be held, so the requirement stays unknown.
    if gates.is_empty() {
        let Some(head) = super::rollup::head_rollup(pull) else {
            return;
        };
        let Some(flagged) = head.required_checks() else {
            return;
        };
        if flagged.is_empty() {
            for context in head.contexts {
                let Some(name) = super::rollup::check_name(context) else {
                    return;
                };
                let gate = RequiredGate {
                    context: name.to_string(),
                    app_id: None,
                };
                if !gates.contains(&gate) {
                    gates.push(gate);
                }
            }
        }
    }
    if gates.is_empty() {
        blockers.requires_status_checks = Some(observed_requirement.unwrap_or(false));
        return;
    }
    blockers.requires_status_checks = Some(true);
    apply_configured_gates(blockers, pull, &gates);
}

/// The gates the GraphQL classic rule requires, with their pinned app. An
/// entry whose name or app cannot be read is kept under a placeholder no
/// check reports, so it can never be taken as satisfied.
pub(super) fn classic_required_gates(pull: &Value) -> Vec<RequiredGate> {
    let Some(checks) = pull
        .pointer("/baseRef/branchProtectionRule/requiredStatusChecks")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let unreadable = || RequiredGate {
        context: "unnamed required check".to_string(),
        app_id: None,
    };
    checks
        .iter()
        .map(|check| {
            let Some(context) = check.get("context").and_then(Value::as_str) else {
                return unreadable();
            };
            let app_id = match check.get("app") {
                None | Some(Value::Null) => None,
                Some(app) => match app.get("databaseId").and_then(Value::as_u64) {
                    Some(app_id) => Some(app_id),
                    None => return unreadable(),
                },
            };
            RequiredGate {
                context: context.to_string(),
                app_id,
            }
        })
        .collect()
}

/// The base `pull` targets, its tip and the sorted union of required gates
/// from the rulesets, REST classic protection and GraphQL classic rule, or
/// `None` when the tip or any gate cannot be read.
fn merge_base(
    pull: &Value,
    base_branch: &str,
    rules: &Value,
    rest_gates: Vec<RequiredGate>,
) -> Option<ForgeMergeBase> {
    let base_sha = pull
        .pointer("/baseRef/target/oid")
        .and_then(Value::as_str)
        .filter(|tip| !tip.is_empty())?;
    let mut gates = orbit_tools::github_cli::ruleset_required_checks(rules).ok()?;
    gates.extend(rest_gates);
    let rule = pull.pointer("/baseRef/branchProtectionRule")?;
    if !rule.is_null() {
        for check in rule.get("requiredStatusChecks")?.as_array()? {
            let app_id = match check.get("app") {
                None | Some(Value::Null) => None,
                Some(app) => Some(app.get("databaseId")?.as_u64()?),
            };
            gates.push(RequiredGate {
                context: check.get("context")?.as_str()?.to_string(),
                app_id,
            });
        }
    }
    gates.sort_by(|a, b| (a.context.as_str(), a.app_id).cmp(&(b.context.as_str(), b.app_id)));
    gates.dedup();
    Some(ForgeMergeBase {
        base_branch: base_branch.to_string(),
        base_sha: base_sha.to_string(),
        required_gates: gates,
    })
}

/// Whether `context` can prove `gate`. A gate pinned to an app is proved only
/// by a check run of that app with exactly its name; a legacy status context
/// never proves it. An unpinned gate is proved by any check of its name.
pub(super) fn proves(context: &Value, gate: &RequiredGate) -> bool {
    let named = super::rollup::check_name(context) == Some(gate.context.as_str());
    match gate.app_id {
        None => named,
        Some(app) => {
            named
                && context.get("__typename").and_then(Value::as_str) == Some("CheckRun")
                && context
                    .pointer("/checkSuite/app/databaseId")
                    .and_then(Value::as_u64)
                    == Some(app)
        }
    }
}

/// How the contexts that prove `gate` stand: failed if any failed, pending if
/// any is unfinished or unclassified, unreported if none proves it.
fn gate_standing(contexts: &[Value], gate: &RequiredGate) -> GateStanding {
    let mut standing = None;
    for context in contexts.iter().filter(|context| proves(context, gate)) {
        let this = match orbit_engine::classify_rollup_context(context) {
            Some(CheckState::Failed) => GateStanding::Failed,
            Some(CheckState::Passed) => {
                if orbit_engine::classify_owed_rollup_context(context) == Some(CheckState::Passed) {
                    GateStanding::Passed
                } else {
                    GateStanding::Inconclusive
                }
            }
            Some(CheckState::Pending) | None => GateStanding::Pending,
        };
        standing = Some(standing.map_or(this, |seen: GateStanding| seen.max(this)));
    }
    standing.unwrap_or(GateStanding::Unreported)
}

/// Put each required gate's name into the blocker bucket the full head rollup
/// supports. A name the forge flagged required keeps that classification
/// unless one of its gates is pinned to an app: then the name stands no
/// better than the pinned source proves, so a check from another app or a
/// legacy status of the same name cannot pass it.
pub(super) fn apply_configured_gates(
    blockers: &mut PullRequestBlockers,
    pull: &Value,
    gates: &[RequiredGate],
) {
    let contexts = super::rollup::head_rollup(pull)
        .map(|head| head.contexts)
        .unwrap_or(&[]);
    let mut names: Vec<&str> = Vec::new();
    for gate in gates {
        if !names.contains(&gate.context.as_str()) {
            names.push(&gate.context);
        }
    }
    for name in names {
        let named: Vec<&RequiredGate> = gates.iter().filter(|gate| gate.context == name).collect();
        let pinned = named.iter().any(|gate| gate.app_id.is_some());
        let flagged = if blockers.failed_required_checks.iter().any(|n| n == name) {
            Some(GateStanding::Failed)
        } else if blockers.pending_required_checks.iter().any(|n| n == name) {
            Some(GateStanding::Pending)
        } else if blockers
            .inconclusive_required_checks
            .iter()
            .any(|n| n == name)
        {
            Some(GateStanding::Inconclusive)
        } else if blockers.passed_required_checks.iter().any(|n| n == name) {
            Some(GateStanding::Passed)
        } else {
            None
        };
        if flagged.is_some() && !pinned {
            blockers
                .unreported_required_checks
                .retain(|existing| existing != name);
            continue;
        }
        let proved = named
            .iter()
            .map(|gate| gate_standing(contexts, gate))
            .max()
            .unwrap_or(GateStanding::Unreported);
        let standing = flagged.map_or(proved, |flagged| flagged.max(proved));
        for bucket in [
            &mut blockers.failed_required_checks,
            &mut blockers.pending_required_checks,
            &mut blockers.passed_required_checks,
            &mut blockers.inconclusive_required_checks,
            &mut blockers.unreported_required_checks,
        ] {
            bucket.retain(|existing| existing != name);
        }
        match standing {
            GateStanding::Failed => push_unique(&mut blockers.failed_required_checks, name),
            GateStanding::Pending => push_unique(&mut blockers.pending_required_checks, name),
            GateStanding::Unreported => {
                push_unique(&mut blockers.unreported_required_checks, name);
            }
            GateStanding::Inconclusive => {
                push_unique(&mut blockers.passed_required_checks, name);
                push_unique(&mut blockers.inconclusive_required_checks, name);
            }
            GateStanding::Passed => push_unique(&mut blockers.passed_required_checks, name),
        }
    }
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|existing| existing == name) {
        names.push(name.to_string());
    }
}
