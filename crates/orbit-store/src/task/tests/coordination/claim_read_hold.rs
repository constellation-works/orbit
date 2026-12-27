//! ORB-41340: six dashboard claim inspections each held the partition shared
//! for close to a minute, and a landing queued behind them ran out its 30 s
//! deadline. A writer's priority over later readers does not help against
//! readers already inside, so a claim read holds the boundary only to fix the
//! snapshot it answers from, and does its work with the locks released.

use orbit_common::OrbitError;
use orbit_common::fs::io::FileLockOptions;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::claim_section::Owner;
use crate::TaskCoordination;
use crate::boundary::{slow_apply, unowned_checkpoint};
use crate::claim::claim_read_checkpoint;
use crate::contract::*;

/// Only a hang guard for channel handshakes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// The writer's lock deadline. The production one is 30 s.
const WRITER_TIMEOUT: Duration = Duration::from_secs(10);

/// Every claim read that answers from one snapshot.
const READS: [ClaimRead; 6] = [
    |claims, _| claims.inspect_execution_claims(),
    |claims, _| claims.inspect_live_execution_claims(),
    |claims, task| claims.inspect_task_execution_claims(task),
    |claims, _| claims.resolve_execution_claims(),
    |claims, _| claims.resolve_live_execution_claims(),
    |claims, task| claims.resolve_task_execution_claims(task),
];

type ClaimRead = fn(&TaskCoordination, &str) -> Result<Vec<ClaimInspection>, OrbitError>;

/// Criterion: readers that overlap without a gap, each still reading when the
/// writer has come and gone, do not hold it back. The bind changes the claim
/// row and its lifecycle row, so a read that saw part of it would answer with
/// a mixed claim: each held read answers wholly from before the bind, and a
/// read that starts after it wholly from after.
#[test]
fn a_claim_mutation_commits_while_overlapping_claim_reads_are_still_reading() {
    let owner = Owner::open(1);
    let admitted = owner.admit("landing");
    let task = admitted.claim.task_id.as_str();
    let writer = owner.boundary_with(FileLockOptions {
        timeout: WRITER_TIMEOUT,
        prefer_exclusive_waiters: true,
        ..FileLockOptions::default()
    });

    std::thread::scope(|scope| {
        let (reading_tx, reading) = mpsc::sync_channel(READS.len());
        let held = READS.map(|read| {
            let (release_tx, release) = mpsc::sync_channel::<()>(1);
            let (claims, reading_tx) = (&owner.boundary, reading_tx.clone());
            let reader = scope.spawn(move || {
                claim_read_checkpoint::set(move || {
                    reading_tx.send(()).expect("signal the started read");
                    // A dropped sender releases the read as well.
                    let _ = release.recv_timeout(HANDSHAKE_TIMEOUT);
                });
                read(claims, task)
            });
            (release_tx, reader)
        });
        for _ in &held {
            reading
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("every read has started on its rows");
        }

        let queued = Instant::now();
        let bound = admitted.try_bind(&writer);
        let waited = queued.elapsed();
        let still_reading = held.iter().all(|(_, reader)| !reader.is_finished());
        let after = READS.map(|read| read(&owner.boundary, task));
        // Release before any assertion, so a failure cannot leave the scope
        // waiting on its readers.
        let before = held.map(|(release, reader)| {
            drop(release);
            reader.join().expect("reader thread")
        });

        let bound = bound.expect("the writer enters while every read is still reading");
        assert_eq!(bound.phase, ExecutionClaimPhase::Running);
        assert!(still_reading, "the reads outlast the writer");
        assert!(
            waited < WRITER_TIMEOUT / 2,
            "the writer waited {waited:?} behind claim reads"
        );
        for (states, phase, bound) in before
            .into_iter()
            .map(|states| (states, ExecutionClaimPhase::Claimed, false))
            .chain(
                after
                    .into_iter()
                    .map(|states| (states, ExecutionClaimPhase::Running, true)),
            )
        {
            let states = states.expect("claim read");
            assert_eq!(states.len(), 1);
            assert_eq!(
                (states[0].claim.phase, states[0].bound_run.is_some()),
                (phase, bound),
                "a read answers from one side of the bind: {:?}",
                states[0]
            );
        }
    });
}

/// A commit that finishes while a claim read is checking for an interrupted
/// one is not interrupted: the check has its unsettled row, and by the time it
/// probes the lease, the committer has settled the row and dropped the lease.
/// The read answers instead of refusing for a recovery nobody owes.
#[test]
fn a_commit_that_finishes_during_the_interrupted_commit_check_is_not_refused() {
    let owner = Owner::open(1);
    let admitted = owner.admit("finishing");
    let task = admitted.claim.task_id.clone();
    let writer = owner.boundary_with(FileLockOptions::default());

    std::thread::scope(|scope| {
        let (applying_tx, applying) = mpsc::channel();
        let (release_tx, release) = mpsc::channel::<()>();
        let (finished_tx, finished) = mpsc::channel();
        scope.spawn(move || {
            slow_apply::set(move || {
                applying_tx.send(()).expect("signal the held apply");
                let _ = release.recv_timeout(HANDSHAKE_TIMEOUT);
            });
            admitted.bind(&writer);
            finished_tx.send(()).expect("signal the finished commit");
        });
        applying
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("the commit reaches its apply");

        let checked = std::rc::Rc::new(std::cell::Cell::new(false));
        let reached = std::rc::Rc::clone(&checked);
        unowned_checkpoint::set(move || {
            reached.set(true);
            drop(release_tx);
            finished
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("the commit finishes under the check");
        });
        let states = owner.boundary.inspect_task_execution_claims(&task);

        assert!(checked.get(), "the check saw the unsettled commit");
        assert_eq!(states.expect("claim read").len(), 1);
    });
}
