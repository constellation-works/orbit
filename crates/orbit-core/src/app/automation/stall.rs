//! Operator-visible reporting for a delivery consumer that stopped making
//! progress.
//!
//! The evaluator decides *that* a consumer is stalled; this module is how a
//! human finds out. One friction record per divergence carries the obligations
//! and the exact way out, and `orbit doctor` reads the same markers so a
//! suspended consumer is visible without knowing which definition to inspect.
//!
//! Deduplication is on the divergence, not the consumer: every consumer
//! observing the branch sees the same rewrite, and one record for it is the
//! useful signal. The record names the consumer that filed it and points at
//! `orbit doctor` for the full set.
//!
//! An automatic settings adoption is reported the same way, deduplicated on
//! the consumer and its identity change, so a retuned definition is visible
//! without anyone having to act on it.
//!
//! The typed `automatic_dedupe_key` column is the durable identity (the
//! `dedupe-key` line stays in the body for compatibility with older
//! consumers). A preliminary read can miss when two evaluations race; the
//! store repeats that lookup and the insert in one immediate transaction so
//! both resolve to one id.

use chrono::{DateTime, Utc};
use orbit_automation::delivery::adopt::AdoptionReport;
use orbit_automation::delivery::stall::StallReport;
use orbit_common::OrbitError;
use orbit_store::contract::FrictionAddParams;
use orbit_types::record::{FrictionDedupeKey, FrictionStatus};
use orbit_types::workflow::automation::recovery::{AutomationStall, CrewOsHold};
use std::fmt::Write as _;
use std::ops::ControlFlow;

use super::consumer_states;
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::runtime::stored::friction::{WorkspaceFrictions, store_for};

/// Tag every automation stall record carries.
const AUTOMATION_TAG: &str = "automation";

/// Tag identifying a rewritten branch history.
const DIVERGENCE_TAG: &str = "history-diverged";

/// Last-resort tag when a workspace's vocabulary knows none of the others.
const FALLBACK_TAG: &str = "other";

/// One stalled consumer on this host, as reported by `orbit doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledConsumer {
    pub consumer: String,
    pub stall: AutomationStall,
}

impl StalledConsumer {
    /// The definition name behind the consumer key.
    pub fn definition(&self) -> &str {
        definition_name(&self.consumer)
    }
}

struct FrictionEntry<'a> {
    title: String,
    body: String,
    wanted: &'a [&'a str],
    at: DateTime<Utc>,
    status: FrictionStatus,
}

/// File one friction for `report`, or reuse the record an earlier evaluation
/// already filed for the same divergence or active non-divergence stall
/// episode. Answers with the record's id so the eventual recovery or reset can
/// link it.
pub(super) fn report(
    runtime: &Host,
    report: &StallReport<'_>,
) -> Result<Option<String>, OrbitError> {
    let base_key = dedupe_key(report)?;
    let mut wanted = vec![AUTOMATION_TAG];
    if report.divergence.is_some() {
        wanted.push(DIVERGENCE_TAG);
    }
    let status = if report.repaired {
        FrictionStatus::Resolved
    } else {
        FrictionStatus::Open
    };

    if report.divergence.is_none() && status == FrictionStatus::Open {
        let frictions = store_for(runtime.stored())?;
        let (key, existing) = resolve_open_episode_key(&frictions, &base_key, report.at)?;
        if let Some(id) = existing {
            return Ok(Some(id));
        }
        return insert_with_key(
            runtime,
            &frictions,
            &key,
            FrictionEntry {
                title: title(report),
                body: body(report, &key),
                wanted: &wanted,
                at: report.at,
                status,
            },
        );
    }

    file(
        runtime,
        &base_key,
        FrictionEntry {
            title: title(report),
            body: body(report, &base_key),
            wanted: &wanted,
            at: report.at,
            status,
        },
    )
}

/// File one friction for an automatic settings adoption, or reuse the record
/// an earlier evaluation filed for the same consumer and identity change.
///
/// Nothing is stalled and no operator is asked for anything: the record
/// exists so an edit that changed the consumer's identity is not invisible.
pub(super) fn report_adoption(
    runtime: &Host,
    report: &AdoptionReport<'_>,
) -> Result<Option<String>, OrbitError> {
    let key = FrictionDedupeKey::new(format!(
        "automation-settings-adopted:{}:{}->{}",
        report.consumer, report.previous_epoch, report.epoch
    ))?;
    let definition = definition_name(report.consumer);
    let changes = report.changes.join(", ");

    let mut body = String::new();
    let _ = writeln!(
        body,
        "Delivery automation adopted an edited `{definition}` definition on its own: only its \
         settings changed, which cannot alter what the retained coverage debt means. Every \
         covered, pending, unresolved, waived and excluded landing and every receipt was kept, \
         and a recovery record attributed to `system:automation` names the old and new \
         identity. No operator action is required; this record exists so the edit is not \
         invisible."
    );
    let _ = writeln!(body);
    let _ = writeln!(body, "- consumer: `{}`", report.consumer);
    let _ = writeln!(body, "- repository: `{}`", report.repository);
    let _ = writeln!(body, "- branch: `{}`", report.branch);
    let _ = writeln!(body, "- changed: {changes}");
    let _ = writeln!(
        body,
        "- identity: `{}` -> `{}`",
        report.previous_epoch, report.epoch
    );
    let _ = writeln!(body);
    let _ = writeln!(
        body,
        "`orbit auto-task recover {definition}` previews the consumer and lists the record."
    );
    let _ = writeln!(body, "dedupe-key: {key}");

    file(
        runtime,
        &key,
        FrictionEntry {
            title: format!(
                "Delivery automation adopted changed settings for {definition}: {changes}"
            ),
            body,
            wanted: &[AUTOMATION_TAG],
            at: report.at,
            status: FrictionStatus::Resolved,
        },
    )
}

/// Find the friction matching `key`, or insert one with that key.
fn file(
    runtime: &Host,
    key: &FrictionDedupeKey,
    entry: FrictionEntry<'_>,
) -> Result<Option<String>, OrbitError> {
    let frictions = store_for(runtime.stored())?;

    if let Some(found) = frictions.find_by_dedupe_key(key)? {
        return Ok(Some(found.record.id));
    }

    insert_with_key(runtime, &frictions, key, entry)
}

fn insert_with_key(
    runtime: &Host,
    frictions: &WorkspaceFrictions,
    key: &FrictionDedupeKey,
    entry: FrictionEntry<'_>,
) -> Result<Option<String>, OrbitError> {
    // Two reporters can both miss the read above. `add_or_reuse_with_key`
    // looks again under the write lock before inserting.
    #[cfg(test)]
    dedupe_miss_hook::run();

    let stored = frictions.add_or_reuse_with_key(
        key,
        FrictionAddParams {
            actor: Some(Box::new(runtime.automated_record_actor(None))),
            model: "system".to_string(),
            title: Some(entry.title),
            body: entry.body,
            tags: tags(entry.wanted, &frictions.tags()?),
            status: entry.status,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: entry.at,
        },
    )?;

    Ok(Some(stored.record.id))
}

/// For non-divergence stalls, reuse an unresolved (open/triaged) record for
/// the current episode, but advance past already-resolved records so a
/// recurring stall files a fresh operator-visible friction.
fn resolve_open_episode_key(
    frictions: &WorkspaceFrictions,
    base: &FrictionDedupeKey,
    at: DateTime<Utc>,
) -> Result<(FrictionDedupeKey, Option<String>), OrbitError> {
    const MAX_STALL_EPISODES: usize = 10_000;
    for episode in 1..=MAX_STALL_EPISODES {
        let candidate = if episode == 1 {
            base.clone()
        } else {
            FrictionDedupeKey::new(format!("{base}:{episode}"))?
        };
        match frictions.find_by_dedupe_key(&candidate)? {
            None => return Ok((candidate, None)),
            Some(found) if found.record.status != FrictionStatus::Resolved => {
                return Ok((candidate, Some(found.record.id)));
            }
            Some(_) => continue,
        }
    }
    let fallback = FrictionDedupeKey::new(format!(
        "{base}:{}",
        at.timestamp_nanos_opt().unwrap_or_else(|| at.timestamp())
    ))?;
    Ok((fallback, None))
}

/// Every consumer in this workspace on this host whose evaluation is suspended
/// by a stall. Read bounded pages to exhaustion; an incomplete scan is an error,
/// never a healthy or partial result.
pub fn stalled_consumers(runtime: &Stored) -> Result<Vec<StalledConsumer>, OrbitError> {
    let Some(machine) = runtime.automation_machine_identity() else {
        return Ok(vec![]);
    };
    let prefix = format!("{machine}/{}/", runtime.base().workspace_id()?);

    let store = runtime.sqlite_store()?;
    let mut stalled = Vec::new();
    let _: ControlFlow<std::convert::Infallible> =
        consumer_states::for_each_workspace_consumer_state(
            &prefix,
            |after, limit| {
                store
                    .read()
                    .and_then(|snapshot| snapshot.automation().states_page(&prefix, after, limit))
            },
            |state| &state.consumer,
            |state| {
                if let Some(stall) = state.stall {
                    stalled.push(StalledConsumer {
                        consumer: state.consumer,
                        stall,
                    });
                }
                Ok(ControlFlow::Continue(()))
            },
        )?;
    Ok(stalled)
}

/// The stable key that identifies this stall across ticks and hosts.
///
/// Divergence stalls deduplicate across consumers observing the same branch
/// rewrite, keyed on the orphaned commit. Non-divergence stalls (such as
/// `crew_os_ineligible`) are scoped per consumer so distinct consumers on the
/// same `(repository, branch)` do not conflate their holds. Persisted in
/// `automatic_dedupe_key` and echoed in the body's `dedupe-key` line for older
/// consumers.
fn dedupe_key(report: &StallReport<'_>) -> Result<FrictionDedupeKey, OrbitError> {
    let key = if let Some(divergence) = report.divergence {
        // The orphaned revision alone identifies the divergence. Keying on the
        // new head as well would file a fresh record every time the branch
        // grew, which is the spam this record exists to replace.
        format!(
            "automation-stall:{}:{}:{}:{}",
            report.repository, report.branch, report.reason, divergence.observed.commit
        )
    } else {
        format!(
            "automation-stall:{}:{}:{}:{}",
            report.consumer, report.repository, report.branch, report.reason
        )
    };

    Ok(FrictionDedupeKey::new(key)?)
}

/// The record's tags, narrowed to the vocabulary this workspace validates.
///
/// The taxonomy is per-workspace data seeded once, so a workspace created
/// before these tags existed does not know them. Losing a tag is acceptable;
/// losing the record because of a tag is not.
fn tags(wanted: &[&str], accepted: &[String]) -> Vec<String> {
    let tags = wanted
        .iter()
        .filter(|tag| accepted.iter().any(|known| known == *tag))
        .map(|tag| (*tag).to_string())
        .collect::<Vec<_>>();

    if !tags.is_empty() {
        return tags;
    }

    accepted
        .iter()
        .find(|known| *known == FALLBACK_TAG)
        .cloned()
        .into_iter()
        .collect()
}

fn title(report: &StallReport<'_>) -> String {
    let definition = definition_name(report.consumer);
    if report.repaired {
        return format!(
            "Delivery automation replayed a rewritten `{}` history for {definition}",
            report.branch
        );
    }

    format!(
        "Delivery automation is stalled on {definition}: {}",
        report.reason
    )
}

fn body(report: &StallReport<'_>, key: &FrictionDedupeKey) -> String {
    let definition = definition_name(report.consumer);
    let mut body = String::new();

    if report.repaired {
        let _ = writeln!(
            body,
            "The `{}` branch history was rewritten in a way the replay proof showed preserved \
             every observed commit's content, so the evaluator reconciled the consumer itself \
             and kept all coverage debt. No operator action is required; this record exists so \
             the rewrite is not invisible.",
            report.branch
        );
    } else if let Some(hold) = report.crew_hold {
        let _ = writeln!(
            body,
            "Delivery automation cannot mint the next `{definition}` action: {}. Every \
             obligation it holds is retained, and nothing new is observed while it waits. {}",
            hold.summary(),
            hold_resumption(hold)
        );
    } else {
        let _ = writeln!(
            body,
            "Delivery automation stopped evaluating `{definition}` and will not resume on its \
             own. Every obligation it holds is retained, and nothing new is observed until an \
             operator decides."
        );
    }

    let _ = writeln!(body);
    let _ = writeln!(body, "- consumer: `{}`", report.consumer);
    let _ = writeln!(body, "- repository: `{}`", report.repository);
    let _ = writeln!(body, "- branch: `{}`", report.branch);
    let _ = writeln!(body, "- reason: `{}`", report.reason);

    if let Some(divergence) = report.divergence {
        let _ = writeln!(
            body,
            "- observed `{}` is no longer reachable from head `{}`",
            divergence.observed.commit, divergence.head.commit
        );
        if !divergence.refusal.is_empty() {
            let _ = writeln!(body, "- replay proof refused: `{}`", divergence.refusal);
        }
        if !divergence.obligations.is_empty() {
            let _ = writeln!(body);
            let _ = writeln!(
                body,
                "Obligations the proof could not map onto the new head:"
            );
            for obligation in &divergence.obligations {
                let _ = writeln!(body, "- {obligation}");
            }
        }
    }

    if let Some(hold) = report.crew_hold.filter(|_| !report.repaired) {
        let _ = writeln!(body);
        let _ = writeln!(body, "{}", hold_remediation(hold, definition));
    } else if !report.repaired {
        let _ = writeln!(body);
        let _ = writeln!(
            body,
            "Resolve it with one of:\n\
             - `orbit auto-task recover {definition} --replay-history --reason \"<why>\"` — \
             reconciles a provable rewrite and retains every obligation.\n\
             - `orbit auto-task reset {definition} --reason \"<why>\"` — forgets the debt above \
             and re-baselines at the current branch head.\n\
             \n\
             Run `orbit auto-task reset {definition}` with no reason first: that previews \
             exactly what would be forgotten."
        );
    }

    let _ = writeln!(body);
    let _ = writeln!(
        body,
        "Consumers sharing this branch share this record; `orbit doctor` lists every stalled \
         consumer on this host."
    );
    let _ = writeln!(body, "dedupe-key: {key}");

    body
}

/// When a `crew_os_ineligible` hold clears by itself. An OS exclusion alone
/// clears once the configuration admits a crew. A refused model also clears as
/// its refusal lapses or a verified success of that model lands. The pool
/// admitting a crew clears it only when that crew can run under the task's
/// effective `os:` tags and its model is not refused on this host and account.
fn hold_resumption(hold: &CrewOsHold) -> String {
    if hold.model_refused.is_empty() {
        return "It resumes on its own at the first evaluation after the configuration admits a crew."
            .to_string();
    }
    let replacement = if hold.os_tags.is_empty() {
        "whose model is not refused".to_string()
    } else {
        os_and_model_replacement(&hold.os_tags)
    };
    format!(
        "It resumes on its own once a refusal above lapses, once a verified success of its model \
         lands on this host and account, or once the pool admits a crew {replacement}."
    )
}

/// The ways out of a `crew_os_ineligible` hold. A replacement crew has to pass
/// every filter the hold still applies: the task's effective `os:` tags, when
/// it has any, and provider-model access on this host and account, when a
/// model is refused. Editing `os:` tags cannot clear a refusal, so that option
/// and an OS-only crew add are offered only when no model is refused.
fn hold_remediation(hold: &CrewOsHold, definition: &str) -> String {
    let mut options = Vec::new();
    if !hold.model_refused.is_empty() {
        options.push(
            "wait for a refusal above to lapse, or for a verified success of its model on this \
             host and account"
                .to_string(),
        );
        let replacement = if hold.os_tags.is_empty() {
            "whose model is not refused on this host and account".to_string()
        } else {
            os_and_model_replacement(&hold.os_tags)
        };
        options.push(format!("add a crew to `{}` {replacement}", hold.pool_key));
    }
    if !hold.excluded.is_empty() && hold.model_refused.is_empty() {
        options.push(format!(
            "add a crew whose executor can run on one of {} to `{}`",
            hold.os_tags.join(", "),
            hold.pool_key
        ));
        options.push(format!(
            "change the definition's `os:` tags with `orbit auto-task update {definition} \
             --tag <tag> ...`"
        ));
    }
    format!("Resolve it with one of:\n- {}.", options.join(";\n- "))
}

/// A replacement crew that passes both filters the evaluator applies: the
/// task's effective `os:` tags, then provider-model access on this host and
/// account.
fn os_and_model_replacement(os_tags: &[String]) -> String {
    format!(
        "whose executor can run on one of {} and whose model is not refused on this host and account",
        os_tags.join(", ")
    )
}

/// The definition name inside a `<machine>/<workspace>/<kind>/<name>` key.
fn definition_name(consumer: &str) -> &str {
    consumer.rsplit('/').next().unwrap_or(consumer)
}

/// A stall's age in whole minutes, for operator-facing reporting.
pub fn stalled_minutes(stall: &AutomationStall, now: DateTime<Utc>) -> i64 {
    now.signed_duration_since(stall.since).num_minutes().max(0)
}

/// Test seam between a missed preliminary lookup and the keyed insert.
///
/// Production has no hook. A test installs one so two reporters can both
/// observe the miss before either insert runs.
#[cfg(test)]
pub(crate) mod dedupe_miss_hook {
    use std::sync::{Arc, Mutex};

    static HOOK: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

    pub(crate) fn install(hook: impl Fn() + Send + Sync + 'static) {
        *HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(hook));
    }

    pub(crate) fn clear() {
        *HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(super) fn run() {
        let hook = HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}
