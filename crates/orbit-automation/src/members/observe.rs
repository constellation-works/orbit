//! Fold observation pages into the bounded member working set.

use orbit_types::workflow::automation::members::*;
use std::collections::{BTreeSet, HashMap};

use super::{MemberHost, MemberPage};
use crate::AutomationError;

pub(super) use orbit_types::workflow::automation::members::MEMBER_CAPACITY as CAPACITY;

pub(super) struct Absorbed {
    pub deferred: usize,
    pub fresh_unready: bool,
}

type AcceptedKey = (String, String, Vec<String>);

/// Per-evaluation memo of host answers shared by the trial fold (which only
/// reads `deferred`) and the real fold in `evaluate`. Both folds walk the
/// same page, so the second fold reuses the first fold's verdicts instead of
/// repeating the host round-trips. The memo lives for one `evaluate` pass
/// only; the next tick asks the host again.
#[derive(Debug, Default)]
pub(super) struct HostMemo {
    accepted: HashMap<AcceptedKey, Option<bool>>,
}

fn accepted_key(member: &StateMember) -> AcceptedKey {
    (
        member.key.clone(),
        member.fingerprint.clone(),
        member.task_ids.clone(),
    )
}

/// Fold one page into the working set without exceeding [`CAPACITY`], and
/// report entries that must wait for room and accepted unready evidence.
/// Entries already
/// retained always update; at capacity, a member's fresh fingerprint takes
/// the place of its superseded assessment, whose receipt stays durable.
pub(super) fn absorb(
    host: &dyn MemberHost,
    members: &mut MemberState,
    page: &MemberPage,
    memo: &mut HostMemo,
) -> Result<Absorbed, AutomationError> {
    let mut absorbed = Absorbed {
        deferred: 0,
        fresh_unready: false,
    };

    for (key, reason) in &page.withheld {
        if members.pending.remove(key).is_none()
            && !members.withheld.contains_key(key)
            && members.retained() >= CAPACITY
        {
            absorbed.deferred += 1;
            continue;
        }
        members.withheld.insert(key.clone(), reason.clone());
    }

    for member in &page.candidates {
        let mut member = member.clone();
        members.withheld.remove(&member.key);
        for task_id in &member.task_ids {
            members.withheld.remove(task_id);
        }

        // Explicit assessments use the same material contract as routines.
        // Reuse the latest accepted output, including an unready verdict,
        // before trusting an older consumer-local assessment or scheduling.
        // The per-evaluation memo serves the trial and real folds from the
        // same verdicts, so the host is asked once per candidate.
        let memo_key = accepted_key(&member);
        let accepted = match memo.accepted.get(&memo_key) {
            Some(cached) => *cached,
            None => {
                let verdict = host.accepted_assessment(&member)?;
                memo.accepted.insert(memo_key.clone(), verdict);
                verdict
            }
        };
        if let Some(ready) = accepted {
            absorbed.fresh_unready |= !ready;
            members.pending.remove(&member.key);
            // The task audit remains the authority. Retire superseded local
            // working state, never mint an automation receipt for this skip.
            if members.assessed.get(&member.key).is_some_and(|assessment| {
                assessment.resulting_fingerprint != member.fingerprint || assessment.ready != ready
            }) {
                members.assessed.remove(&member.key);
            }
            if members
                .active
                .as_ref()
                .is_none_or(|active| active.member_for(&member.key).is_none())
            {
                members.failed.remove(&member.key);
            }
            continue;
        }

        // Already assessed at exactly this fingerprint: nothing left to apply.
        if members
            .assessed
            .get(&member.key)
            .is_some_and(|assessed| assessed.resulting_fingerprint == member.fingerprint)
        {
            members.pending.remove(&member.key);
            continue;
        }

        // Re-seeing a member preserves how long it has waited, and an unchanged
        // fingerprint also preserves when it last changed.
        if let Some(old) = members.pending.get(&member.key) {
            member.first_seen = old.first_seen;
            if old.fingerprint == member.fingerprint {
                member.changed_at = old.changed_at;
            }
        } else if members.retained() >= CAPACITY && members.assessed.remove(&member.key).is_none() {
            absorbed.deferred += 1;
            continue;
        }

        members.pending.insert(member.key.clone(), member);
    }

    Ok(absorbed)
}

/// Every key `page` observes: each candidate's member key and task ids, and
/// each key it withheld.
pub(super) fn observed(page: &MemberPage) -> BTreeSet<String> {
    page.candidates
        .iter()
        .flat_map(|member| std::iter::once(&member.key).chain(&member.task_ids))
        .chain(page.withheld.keys())
        .cloned()
        .collect()
}

/// Drop each failed record whose member is now pending at a fresh
/// fingerprint: it no longer withholds anything, and the member's next
/// failure records itself afresh. The in-flight attempt's members and the
/// `kept` keys keep theirs.
pub(super) fn retire_superseded(members: &mut MemberState, kept: &BTreeSet<String>) {
    let pending = &members.pending;
    let active = &members.active;
    members.failed.retain(|key, failed| {
        kept.contains(key)
            || active
                .as_ref()
                .is_some_and(|active| active.member_for(key).is_some())
            || !pending.get(key).is_some_and(|pending| {
                failed
                    .member_for(key)
                    .is_some_and(|retired| retired.fingerprint != pending.fingerprint)
            })
    });
}

/// Rewrite each failed record a release before [ORB-14177] stored with its
/// whole batch as that member's own failure record. The member, its
/// fingerprint and the attempt identity survive unchanged, so the record
/// suppresses exactly what it did; only its siblings' copies go.
pub(super) fn compact_failed(members: &mut MemberState) {
    for (key, failed) in &mut members.failed {
        if failed.exhausted
            && !failed.members.is_empty()
            && let Some(record) = failed.failure_record(key)
        {
            *failed = record;
        }
    }
}

/// Retire the working state and failed records of members the source no
/// longer observes. Observation is paged, so absence from one page proves
/// nothing: the host answers for every retained key by identity instead.
/// Receipts stay durable, and a member that returns is assessed afresh. The
/// in-flight attempt's members and the `kept` keys stay.
pub(super) fn retire_unobserved(
    host: &dyn MemberHost,
    members: &mut MemberState,
    kept: BTreeSet<String>,
) -> Result<(), AutomationError> {
    let keys = members
        .pending
        .keys()
        .chain(members.assessed.keys())
        .chain(members.withheld.keys())
        .chain(members.failed.keys())
        .cloned()
        .collect();
    retire_missing(host, members, keys, kept)
}

/// Retire the exhausted failed records whose members the source no longer
/// observes, with the working state they left behind, without waiting for
/// capacity pressure: a request whose holder closed would otherwise report
/// `needs_attention` for good. The host answers by identity in one read
/// bounded by the failed records, which the store caps at [`CAPACITY`], and
/// no read happens while none is exhausted. Pending members without a failed
/// record still retire through admission or capacity pressure. The in-flight
/// attempt's members and the `kept` keys stay, and receipts stay durable.
pub(super) fn retire_closed_failures(
    host: &dyn MemberHost,
    members: &mut MemberState,
    kept: BTreeSet<String>,
) -> Result<(), AutomationError> {
    let keys = members
        .failed
        .iter()
        .filter(|(_, failed)| failed.exhausted)
        .map(|(key, _)| key.clone())
        .collect();
    retire_missing(host, members, keys, kept)
}

/// Ask the host which of `keys`, less the in-flight attempt's members and the
/// `kept` keys, it still observes, and drop the rest from every working set.
fn retire_missing(
    host: &dyn MemberHost,
    members: &mut MemberState,
    keys: BTreeSet<String>,
    mut kept: BTreeSet<String>,
) -> Result<(), AutomationError> {
    if let Some(active) = &members.active {
        kept.extend(active.members().iter().map(|member| member.key.clone()));
    }

    let keys = keys.difference(&kept).cloned().collect::<BTreeSet<_>>();
    if keys.is_empty() {
        return Ok(());
    }

    let observable = host.observable(&keys)?;
    for key in keys.difference(&observable) {
        members.pending.remove(key);
        members.assessed.remove(key);
        members.withheld.remove(key);
        members.failed.remove(key);
    }

    Ok(())
}
