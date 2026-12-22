//! Completion observes a pull request through the run's two readers alone.

use orbit_engine::HostEnvironment;
use orbit_types::workflow::{CompletionHoldRule, UNMET_CRITERIA_REPORTED_EVENT};
use std::path::{Path, PathBuf};

use super::completion_observation::{
    CustomPrReaderHost, ReaderProbe, complete_through_custom_host,
};
use super::owed_evidence::bubblewrap_coverage;
use super::*;

/// Answers every pull request read. The run's host sees none of them.
struct FakePrReader<'a> {
    forge: &'a DeliveryHost,
    /// Reported in place of the forge's head.
    head: Option<String>,
    failure: Option<&'static str>,
}

impl FakePrReader<'_> {
    fn answer(&self, operation: &str, input: Value) -> Result<Value, OrbitError> {
        if let Some(failure) = self.failure {
            return Err(OrbitError::Execution(failure.into()));
        }
        let mut answer = self.forge.run_private_vcs_operation(operation, input)?;
        if let Some(head) = &self.head
            && let Some(reported) = answer.pointer_mut("/pull_request/headRefOid")
        {
            *reported = json!(head);
        }
        Ok(answer)
    }
}

impl orbit_engine::pr::Reader for FakePrReader<'_> {
    fn observe(
        &self,
        query: orbit_engine::pr::StatusQuery<'_>,
    ) -> Result<orbit_engine::pr::StatusAnswer, OrbitError> {
        let (operation, input) = query.into_operation();
        self.answer(operation, input)
            .map(orbit_engine::pr::StatusAnswer::from_response)
    }

    fn read(&self, query: orbit_engine::pr::Query<'_>) -> Result<Value, OrbitError> {
        let (operation, input) = query.into_operation();
        self.answer(operation, input)
    }
}

/// Answers from fixed values, never from a repository.
struct FakeGitReader {
    changed_paths: Result<Vec<String>, &'static str>,
    reads: Mutex<Vec<String>>,
}

impl FakeGitReader {
    fn new(changed_paths: Result<&str, &'static str>) -> Self {
        Self {
            changed_paths: changed_paths.map(|path| vec![path.to_owned()]),
            reads: Mutex::default(),
        }
    }

    fn record(&self, read: String) {
        self.reads.lock().unwrap().push(read);
    }
}

impl orbit_engine::git::Reader for FakeGitReader {
    fn revision(&self, _workspace: &Path, reference: &str) -> Result<String, OrbitError> {
        self.record(format!("revision {reference}"));
        Ok("b".repeat(40))
    }

    fn status(&self, _workspace: &Path) -> Result<Vec<u8>, OrbitError> {
        self.record("status".into());
        Ok(Vec::new())
    }

    fn changed_paths(
        &self,
        _workspace: &Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, OrbitError> {
        self.record(format!("changed {base} {head}"));
        self.changed_paths
            .clone()
            .map_err(|message| OrbitError::Execution(message.into()))
    }

    fn remote_ref(
        &self,
        _workspace: &Path,
        reference: &str,
        _purpose: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.record(format!("remote {reference}"));
        Ok(None)
    }
}

/// Make the checkout unreadable, so a Git command outside the fake reader fails.
fn hide_repository(fx: &Fixture) -> PathBuf {
    let hidden = fx.repo.with_file_name("hidden-git");
    fs::rename(fx.repo.join(".git"), &hidden).unwrap();
    hidden
}

fn risky_paths() -> CompletionHoldRule {
    CompletionHoldRule {
        name: Some("risky-paths".into()),
        paths: vec!["risky/**".into()],
        ..Default::default()
    }
}

/// Complete with both fakes and no merge authority. The run binds its pull
/// request reader once, however many reads it makes.
fn complete_with_fakes(
    fx: &Fixture,
    inner: &DeliveryHost,
    git: &FakeGitReader,
    reader: &FakePrReader<'_>,
) -> (Res<Value>, Vec<String>) {
    let probe = ReaderProbe::default();
    let host = CustomPrReaderHost {
        inner,
        reader,
        git: Some(git),
        probe: &probe,
        deny_mutations: true,
    };
    let result = with_completion_clock(|| complete_through_custom_host(fx, &host));
    assert_eq!(*probe.pr_binds.lock().unwrap(), 1, "{result:?}");
    let private = probe.private_ops.lock().unwrap().clone();
    (result, private)
}

/// Leave one criterion owed to the required checks and one to `test`.
fn seed_owed_check_evidence(host: &DeliveryHost, test: &str) {
    let report = json!({
        "run_id": "impl-run",
        "criteria": [
            {"criterion": 1, "status": "partial", "reason": "checks run on the pull request",
             "owed_to": "required_checks"},
            {"criterion": 2, "status": "partial", "reason": "namespace refused",
             "owed_to": "bubblewrap_tests", "bubblewrap_tests": [test]},
        ]
    });
    locked(&host.history)
        .entry(TASK_ID.to_string())
        .or_default()
        .push(
            TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
                .with_note(Some(report.to_string())),
        );
}

/// The checks that permit the merge, the base confirmed right before it and
/// the evidence read after it all come from the reader bound at the start.
#[test]
fn completion_merges_and_settles_owed_evidence_through_one_bound_reader() {
    let test_id = "orbit-engine example::test";
    isolated(
        "completion_reader::completion_merges_and_settles_owed_evidence_through_one_bound_reader",
        |sandbox| {
            let (fx, inner) = fx_host(sandbox);
            open_for_completion(&fx, &inner);
            fx.script_checks(&["success"]);
            seed_owed_check_evidence(&inner, test_id);
            inner.script_bubblewrap(vec![Ok(Some(bubblewrap_coverage(
                &fx.candidate,
                &[test_id],
            )))]);
            let reader = FakePrReader {
                forge: &inner,
                head: None,
                failure: None,
            };
            let probe = ReaderProbe::default();
            let host = CustomPrReaderHost {
                inner: &inner,
                reader: &reader,
                git: None,
                probe: &probe,
                deny_mutations: false,
            };
            let completed = with_completion_clock(|| complete_through_custom_host(&fx, &host))
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(completed["merge"]["merged"], true, "{completed}");
            assert_eq!(
                completed["unmet_criteria_task_ids"],
                json!([]),
                "{completed}"
            );
            assert_eq!(
                inner.bubblewrap_calls(),
                vec![(42, fx.candidate.clone(), true)]
            );
            assert_landed_exactly(&fx, &inner, &fx.candidate, "one bound reader");
            assert_eq!(*probe.pr_binds.lock().unwrap(), 1);
        },
    );
}

#[test]
fn completion_observes_through_two_fake_readers_and_authorizes_nothing_without_them() {
    isolated(
        "completion_reader::completion_observes_through_two_fake_readers_and_authorizes_nothing_without_them",
        |sandbox| {
            // The held path and the unread diff both come from the Git reader.
            for (changed, matched) in [
                (Ok("risky/auth.rs"), "risky/auth.rs"),
                (Err("diff refused"), "changed files unreadable"),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, inner) = fx_host(row);
                    open_for_completion(&fx, &inner);
                    inner.set_completion_hold_rules(vec![risky_paths()]);
                    let git = FakeGitReader::new(changed);
                    let reader = FakePrReader {
                        forge: &inner,
                        head: None,
                        failure: None,
                    };
                    let hidden = hide_repository(&fx);
                    let (output, private) = complete_with_fakes(&fx, &inner, &git, &reader);
                    fs::rename(hidden, fx.repo.join(".git")).unwrap();
                    let output = output.unwrap_or_else(|error| panic!("{matched}: {error}"));
                    assert_eq!(output["held_task_ids"], json!([TASK_ID]), "{matched}");
                    let recorded = output["completion_hold"]["matched"].as_str().unwrap();
                    assert!(recorded.contains(matched), "{recorded}");
                    assert_eq!(
                        *git.reads.lock().unwrap(),
                        [
                            format!("revision refs/heads/{BASE}"),
                            format!("changed refs/heads/{BASE} {}", fx.candidate),
                        ],
                        "{matched}"
                    );
                    assert!(private.is_empty(), "{matched}: {private:?}");
                    assert_nothing_landed(&fx, &inner, TaskStatus::Review, matched);
                });
            }

            // A failed read and a changed head stop completion before any
            // effect could ask for the repository.
            let foreign = "f".repeat(40);
            for (head, failure, expected) in [
                (None, Some("reader refused"), "reader refused"),
                (Some(foreign.clone()), None, foreign.as_str()),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, inner) = fx_host(row);
                    open_for_completion(&fx, &inner);
                    let git = FakeGitReader::new(Ok("safe/file.txt"));
                    let reader = FakePrReader {
                        forge: &inner,
                        head,
                        failure,
                    };
                    let hidden = hide_repository(&fx);
                    let (result, private) = complete_with_fakes(&fx, &inner, &git, &reader);
                    fs::rename(hidden, fx.repo.join(".git")).unwrap();
                    let error = result.expect_err(expected).to_string();
                    assert!(error.contains(expected), "{error}");
                    assert!(private.is_empty(), "{expected}: {private:?}");
                    assert_nothing_landed(&fx, &inner, TaskStatus::Review, expected);
                });
            }

            // Every read of a mergeable pull request is answered by the
            // fakes. Neither one can merge it.
            in_fresh_row(sandbox, |row| {
                let (fx, inner) = fx_host(row);
                open_for_completion(&fx, &inner);
                inner.set_completion_hold_rules(vec![risky_paths()]);
                let git = FakeGitReader::new(Ok("safe/file.txt"));
                let reader = FakePrReader {
                    forge: &inner,
                    head: None,
                    failure: None,
                };
                let (result, private) = complete_with_fakes(&fx, &inner, &git, &reader);
                let error = result.expect_err("no merge authority").to_string();
                assert!(
                    error.contains("PR merge requires an owner merger"),
                    "{error}"
                );
                assert!(private.is_empty(), "{private:?}");
                assert_nothing_landed(&fx, &inner, TaskStatus::Review, "no merge authority");
            });
        },
    );
}
