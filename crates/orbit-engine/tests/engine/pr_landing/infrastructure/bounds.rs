//! Public completion regressions for rerun scope, DAG work and absolute budgets.

use orbit_engine::test_support::impl_test_host;

use super::*;

#[cfg(unix)]
const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEugIBADANBgkqhkiG9w0BAQEFAASCBKQwggSgAgEAAoIBAQCm2u0dz1peTq24\n\
hrMtjjX3pNRgq6HkFYgmXQeCM6v4I0saUprgYl+/nCzhjMYmDCmAMsSd05H/WQF3\n\
7S1s/zxip4T8n/ZK2F4d/eDbWww5zWbYNJctLvjJqbJtv5WuOzhbvoQ2Y/kVxZQn\n\
IOMKyjXD9hVj/1JMoPhDYMj0WDe3eBo6A7A2zGmAbDgZ1//AVNQlo42YBvMdlkoJ\n\
wD6y1d0cQb7gLoVNF8DHpGr39gpRqWEreO80+onas4cPFLy1a8LCq68GXNJWP4kM\n\
CEnLp69wOjafsToTEVw9CtYVHpLZq0fvG52nwQrlAxtisnMz4mVXuwlELiHBsNUf\n\
2i1EYab5AgMBAAECggEACpAvlMSMzw2iF92HOGoZZo0r2Nbkz+DBFtSq5gZJa9Mo\n\
LQlvvqbbsvC7MqhL3xrEAda09dzwED9dRW9hgdYCx6gdVjT2TbS2+KUa+CgidQJY\n\
8XUa4QRpQbMZlbMcUcR0A/LiweLAYS15/KQrW4KDtt08a3E9j5ZdQT6+WiG/nUDG\n\
AnMLUHwZcuXD1CV8c7xnp/r1BI1NGDZHkkzhaiKD7O8YF9Dm2aER6/RVjV1FBWbg\n\
jSB0tFYnjWEF6MtlaoJKqeGJuJc8mOXdcjw4IjrJw2dXfY9JFJ5b5jFMNsyJ8Uoi\n\
Vz1nYb2l7xOgxktLTnYmV5Z7N/6Xg9AXd5ESh2mHhQKBgQDerHHohl+BMs7AjQeG\n\
JZVcu5/7NYghWyfBqqGvdjaeai8m779g3ZASTfIimCERCLMRG984pqcrXYB3aem4\n\
Y5+t/JYLqp643QIoH/LvBOPkfo+eJTJSQA5Oa8Ov2V+vO21ITOXulaoI3DqR2+Pm\n\
L5sRdUPY1ho8zPb91OMUZOLVfwKBgQC/09gia2rgGNjXQTXgI4yZon6qqe0aGpSN\n\
45CaCJymU5szADrm0x8QNY/iNw7jRx4NLRfnQFfxHvIST0KyglAM3YTJizGX5FNC\n\
7dTqVBD7XjFrkNh08Rhe68wnJycOskpcmEqfwn4xcCkcAtKl1flpIE0urEjdV3kJ\n\
ejIELE9vhwKBgBNPGtWSCWgXsswJrrRYP/p5nqbW/oX99JWbqUeg1Z2pEYur0Imi\n\
zOJ5ddzAGmXyvixmoVW1RdvB0OkJ+yVtJiSdOZmrYvYe3BgEpTlK0EQ5IVUSXqm5\n\
OkRcnex6ygxU9+YEHRAyVDtOdZm+WqXUTPsXkxmTf1T0ZRqfwk07blwbAoGAN2xG\n\
mxM8CslDBVZC8aJzwgPP4xE7fvpFB4XDRq3MTMYFJkQfwIcpB27iRnKv63ylsxrf\n\
OCJABltxh1a9J4Q9CqqJ7g04Y/FFGSZMCPQHAAlj7/cmgwsRhoNMNde7EiTzFTOv\n\
A9+WxEPqrLwoDl/3MqdxhVWjq8fVIabbgpcm0EsCfwR4UYOfsGFcIJl9CAIiVRka\n\
u44WfM0XDgDiTU0/jwShujodtpLxSItBlePia5LVhCnUzAOwWNyqQ8N18Q0FP0ZQ\n\
FjOSep46iySeOWMhVNShL0N8ASafJp8HiCZe+o4C6b4dRRVHTqWC4smRLAfFfMEa\n\
BCHfmiJz+zMwgBzvMH4=\n\
-----END PRIVATE KEY-----\n";

const PR_READ: &str = "workflow prerequisite read repos/{owner}/{repo}/pulls/42";

fn complete_infrastructure(
    host: &DeliveryHost,
    fx: &Fixture,
) -> Result<Value, orbit_common::OrbitError> {
    let mut input = fx.complete_ungated_input();
    input["auto_fix"] = json!(true);
    input["completion"] = json!("review");
    action(host, "pr_complete", &input)
}

fn rerun_count(fx: &Fixture) -> usize {
    fs::read_to_string(fx.forge.join("calls"))
        .unwrap()
        .lines()
        .filter(|line| *line == "run rerun")
        .count()
}

#[test]
fn prerequisite_bounds_entire_repeated_failed_job() {
    isolated(
        "infrastructure::bounds::prerequisite_bounds_entire_repeated_failed_job",
        |sandbox| {
            for case in [
                "prior_write",
                "later_write",
                "prior_action",
                "other_failed",
                "cancelled",
                "container",
                "shell_env",
                "host_env",
                "foreign_repo_env",
                "safe_prior_read",
                "legacy_codeql",
                "legacy_wildcard_app",
                "legacy_write",
                "legacy_binding",
                "legacy_output",
                "successful_dependent_read",
                "successful_dependent_write",
                "transitive_dependent_write",
                "fresh_release",
                "fresh_write_authority",
                "fresh_unknown_action",
                "fresh_foreign_token",
                "fresh_other_secret",
                "provider_unknown_step",
                "provider_unknown_outcome",
                "provider_incomplete",
                "actor",
                "actual_ci",
                "actual_codeql",
            ] {
                in_fresh_row(sandbox, |row| {
                    let mut source: Value = serde_yaml::from_str(SOURCE).unwrap();
                    match case {
                        "prior_write" | "later_write" | "prior_action" | "safe_prior_read" => {
                            let step = match case {
                                "prior_action" => {
                                    json!({"name":"Setup","uses":"actions/checkout@deadbeef"})
                                }
                                "safe_prior_read" => {
                                    json!({"name":"Setup","run":"gh api --method GET repos/example/pulls/42"})
                                }
                                _ => {
                                    json!({"name":"Setup","run":"gh api --method POST repos/example/issues"})
                                }
                            };
                            let steps = source["jobs"]["state"]["steps"].as_array_mut().unwrap();
                            if case == "later_write" {
                                steps.push(step);
                            } else {
                                steps.insert(0, step);
                            }
                        }
                        "other_failed" => {
                            source["jobs"]["writer"] = json!({"name":"Writer","runs-on":"ubuntu-latest","steps":[{"run":"gh api -X DELETE repos/example/issues/42"}]});
                        }
                        "container" => source["jobs"]["state"]["container"] = json!("untrusted"),
                        "shell_env" => {
                            source["jobs"]["state"]["env"] = json!({"BASH_ENV":"setup.sh"})
                        }
                        "host_env" => source["env"] = json!({"GH_HOST":"foreign.example"}),
                        "foreign_repo_env" => {
                            source["jobs"]["state"]["env"] = json!({"GH_REPO":"foreign/repo"})
                        }
                        case if case.starts_with("actual_") => {
                            // Exercise the repository's actual source, not a copy of its command.
                            let name = match case {
                                "actual_ci" => "ci.yml",
                                "actual_codeql" => "codeql.yml",
                                _ => unreachable!(),
                            };
                            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                                .join("../../.github/workflows")
                                .join(name);
                            source =
                                serde_yaml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
                        }
                        case if case.starts_with("legacy_") => {
                            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
                                "tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml",
                            );
                            source =
                                serde_yaml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
                            let step = &mut source["jobs"]["pr-state"]["steps"][0];
                            match case {
                                "legacy_write" => {
                                    step["run"] = json!(
                                        step["run"]
                                            .as_str()
                                            .unwrap()
                                            .replace("gh api ", "gh api --method POST ")
                                    )
                                }
                                "legacy_binding" => {
                                    step["env"]["PR_NUMBER"] = json!("$(touch marker)")
                                }
                                "legacy_output" => {
                                    step["run"] = json!(
                                        step["run"]
                                            .as_str()
                                            .unwrap()
                                            .replace("$GITHUB_OUTPUT", "$GITHUB_ENV")
                                    )
                                }
                                _ => {}
                            }
                        }
                        "successful_dependent_read"
                        | "successful_dependent_write"
                        | "transitive_dependent_write"
                        | "fresh_release" => {
                            source["jobs"]["writer"] = json!({"name":"Writer","needs":if case == "transitive_dependent_write" {"bridge"} else {"state"},"if":"${{ always() }}","runs-on":"ubuntu-latest","steps":[{"name":"Write","run":"gh api -X POST repos/example/issues"}]});
                            if case == "successful_dependent_read" {
                                source["jobs"]["writer"]["steps"][0]["run"] =
                                    json!("gh api repos/example/pulls/42");
                            }
                            if case == "transitive_dependent_write" {
                                source["jobs"]["bridge"] = json!({"name":"Bridge","needs":"state","runs-on":"ubuntu-latest","steps":[{"name":"Read","run":"gh api repos/example/pulls/42"}]});
                            }
                        }
                        "fresh_write_authority" => {
                            source["jobs"]["protected"]["permissions"] = json!({"contents":"write"})
                        }
                        "fresh_foreign_token" => {
                            source["jobs"]["protected"]["env"] = json!({"GH_TOKEN":"foreign"})
                        }
                        "fresh_other_secret" => {
                            source["jobs"]["protected"]["env"] =
                                json!({"DEPLOY_TOKEN":"${{ secrets.DEPLOY_TOKEN }}"})
                        }
                        "fresh_unknown_action" => {
                            source["jobs"]["protected"]["steps"] =
                                json!([{"uses":"unknown/action@main"}])
                        }
                        "cancelled"
                        | "provider_unknown_step"
                        | "provider_unknown_outcome"
                        | "provider_incomplete"
                        | "actor" => {}
                        _ => unreachable!(),
                    }
                    let raw_source = if case == "legacy_codeql" {
                        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(
                            "tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml",
                        ))
                        .unwrap()
                    } else {
                        if case == "actual_ci" {
                            // Keep the live prerequisite graph and the state/scope
                            // job bodies. Unrelated CI step bodies do not affect
                            // this graph test, and serializing them expands ci.yml
                            // past the production source limit.
                            for (id, job) in source["jobs"].as_object_mut().unwrap() {
                                if !matches!(id.as_str(), "pr-state" | "scope") {
                                    job["steps"] = json!([{"run":"true"}]);
                                }
                            }
                        }
                        serde_yaml::to_string(&source).unwrap()
                    };
                    let fx = fixture_with_source(row, &raw_source);
                    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                    action(
                        &host,
                        "pr_open",
                        &fx.open_input(&fx.candidate, &fx.base_sha),
                    )
                    .unwrap();
                    setup(&fx, "positive");
                    if case.starts_with("actual_") || case.starts_with("legacy_") {
                        update(&fx, "jobs", |value| {
                            value["jobs"][0]["name"] = json!("Live PR state");
                            value["jobs"][0]["steps"][0]["name"] = json!("Read live PR state");
                        });
                        update(&fx, "checks-before", |value| {
                            value["check_runs"][0]["name"] = json!("Live PR state")
                        });
                        let context = match case {
                            "actual_ci" => "Check / Clippy / Test",
                            "actual_codeql"
                            | "legacy_codeql"
                            | "legacy_wildcard_app"
                            | "legacy_write"
                            | "legacy_binding"
                            | "legacy_output" => "Analyze (rust)",
                            _ => unreachable!(),
                        };
                        update(&fx, "rules", |value| {
                            value[0]["parameters"]["required_status_checks"][0]["context"] =
                                json!(context)
                        });
                        update(&fx, "checks-after", |value| {
                            value["check_runs"][0]["name"] = json!(context)
                        });
                    }
                    if matches!(case, "legacy_codeql" | "legacy_wildcard_app") {
                        update(&fx, "jobs", |value| {
                            value["jobs"][0]["steps"] = json!([
                                {"name":"Set up job","number":1,"status":"completed","conclusion":"success"},
                                {"name":"Read live PR state","number":2,"status":"completed","conclusion":"failure"},
                                {"name":"Complete job","number":3,"status":"completed","conclusion":"success"}
                            ]);
                        });
                    }
                    if case == "legacy_wildcard_app" {
                        update(&fx, "rules", |value| {
                            value[0]["parameters"]["required_status_checks"][0]["integration_id"] =
                                Value::Null
                        });
                    }
                    if case == "actual_ci" {
                        update(&fx, "rules", |value| {
                            let gates = value[0]["parameters"]["required_status_checks"]
                                .as_array_mut()
                                .unwrap();
                            for (id, job) in source["jobs"].as_object().unwrap() {
                                if id != "pr-state" && job.get("strategy").is_none() {
                                    let context = job["name"].as_str().unwrap_or(id);
                                    if !gates.iter().any(|gate| gate["context"] == context) {
                                        gates.push(json!({"context":context,"integration_id":900}));
                                    }
                                }
                            }
                        });
                        update(&fx, "checks-after", |value| {
                            let contexts: Value = serde_json::from_slice(
                                &fs::read(fx.forge.join("infra-rules")).unwrap(),
                            )
                            .unwrap();
                            let gates = contexts[0]["parameters"]["required_status_checks"]
                                .as_array()
                                .unwrap();
                            let prototype = value["check_runs"][0].clone();
                            *value = json!({"total_count":gates.len(),"check_runs":gates.iter().enumerate().map(|(index, gate)| { let mut check = prototype.clone(); check["name"] = gate["context"].clone(); check["id"] = json!(1200+index); check }).collect::<Vec<_>>()});
                        });
                    }
                    if matches!(
                        case,
                        "successful_dependent_read"
                            | "successful_dependent_write"
                            | "transitive_dependent_write"
                    ) {
                        update(&fx, "jobs", |value| {
                            let row = value["jobs"]
                                .as_array_mut()
                                .unwrap()
                                .iter_mut()
                                .find(|row| row["name"] == "Writer")
                                .unwrap();
                            row["conclusion"] = json!("success");
                            row["steps"] = json!([{"name":"Write","number":1,"status":"completed","conclusion":"success"}]);
                        });
                    }
                    match case {
                        "provider_unknown_step" => update(&fx, "jobs", |value| {
                            value["jobs"][0]["steps"].as_array_mut().unwrap().push(json!({"name":"Post action","number":2,"status":"completed","conclusion":"success"}));
                        }),
                        "provider_unknown_outcome" => update(&fx, "jobs", |value| {
                            value["jobs"][0]["steps"][0]["status"] = json!("unknown")
                        }),
                        "provider_incomplete" => update(&fx, "jobs", |value| {
                            value["jobs"].as_array_mut().unwrap().truncate(1);
                            value["total_count"] = json!(1);
                        }),
                        "actor" => update(&fx, "run-before", |value| {
                            value.as_object_mut().unwrap().remove("actor");
                        }),
                        _ => {}
                    }
                    if matches!(case, "other_failed" | "cancelled") {
                        update(&fx, "jobs", |value| {
                            let mut extra = value["jobs"][0].clone();
                            extra["id"] = json!(3000);
                            extra["name"] = json!("Writer");
                            extra["conclusion"] = json!(if case == "cancelled" {
                                "cancelled"
                            } else {
                                "failure"
                            });
                            value["jobs"]
                                .as_array_mut()
                                .unwrap()
                                .retain(|row| row["name"] != "Writer");
                            value["jobs"].as_array_mut().unwrap().push(extra);
                            value["total_count"] = json!(value["jobs"].as_array().unwrap().len());
                        });
                    }
                    let allowed = matches!(
                        case,
                        "safe_prior_read"
                            | "legacy_codeql"
                            | "legacy_wildcard_app"
                            | "successful_dependent_read"
                    ) || case == "actual_ci";
                    let result = orbit_engine::test_support::with_vcs_retry_wait(
                        |_| {},
                        || complete_infrastructure(&host, &fx),
                    );
                    assert_eq!(result.is_ok(), allowed, "{case}: {result:?}");
                    assert_eq!(rerun_count(&fx), usize::from(allowed), "{case}");
                    assert_eq!(
                        pr_infrastructure_reservations(&host.history(TASK_ID))
                            .unwrap()
                            .len(),
                        usize::from(allowed),
                        "{case}"
                    );
                    assert!(fx.merge_requests().is_empty());
                });
            }
        },
    );
}

#[test]
fn prerequisite_dag_work_is_bounded_by_nodes_and_edges() {
    isolated(
        "infrastructure::bounds::prerequisite_dag_work_is_bounded_by_nodes_and_edges",
        |sandbox| {
            for case in [
                "converging",
                "cycle",
                "unresolved",
                "oversized",
                "source_between_limits",
                "source_oversized",
            ] {
                in_fresh_row(sandbox, |row| {
                    let mut source: Value = serde_yaml::from_str(SOURCE).unwrap();
                    let jobs = source["jobs"].as_object_mut().unwrap();
                    let count = if case == "oversized" { 99 } else { 12 };
                    for index in 1..=count {
                        let needs = if index == 1 {
                            json!(["state"])
                        } else if index == 2 {
                            json!(["j1", "state"])
                        } else {
                            json!([format!("j{}", index - 1), format!("j{}", index - 2)])
                        };
                        jobs.insert(format!("j{index}"),json!({"needs":needs,"runs-on":"ubuntu-latest","steps":[{"name":"Read graph","run":"gh api repos/example/pulls/42"}]}));
                    }
                    if case == "cycle" {
                        jobs.get_mut("j1").unwrap()["needs"] = json!(["j12"]);
                    }
                    if case == "unresolved" {
                        jobs.get_mut("j1").unwrap()["needs"] = json!(["absent"]);
                    }
                    let node_count = jobs.len();
                    let edge_count: usize = jobs
                        .values()
                        .map(|job| match &job["needs"] {
                            Value::Array(edges) => edges.len(),
                            Value::String(_) => 1,
                            _ => 0,
                        })
                        .sum();
                    let mut source = serde_yaml::to_string(&source).unwrap();
                    match case {
                        "source_between_limits" => {
                            source.push_str(&format!("\n# {}\n", "x".repeat(70 * 1024)));
                        }
                        "source_oversized" => {
                            source.push_str(&format!("\n# {}\n", "x".repeat(256 * 1024)));
                        }
                        _ => {}
                    }
                    if case == "source_between_limits" {
                        assert!(source.len() > 64 * 1024 && source.len() < 256 * 1024);
                    } else if case == "source_oversized" {
                        assert!(source.len() > 256 * 1024);
                    }
                    let fx = fixture_with_source(row, &source);
                    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                    action(
                        &host,
                        "pr_open",
                        &fx.open_input(&fx.candidate, &fx.base_sha),
                    )
                    .unwrap();
                    setup(&fx, "positive");
                    let work = std::rc::Rc::new(std::cell::Cell::new(0));
                    let observed = std::rc::Rc::clone(&work);
                    let result = orbit_engine::test_support::with_prerequisite_clock(
                        || 1000,
                        move |label, _| {
                            if matches!(
                                label,
                                "workflow node"
                                    | "workflow edge"
                                    | "selection node"
                                    | "selection edge"
                            ) {
                                observed.set(observed.get() + 1);
                                assert!(
                                    observed.get() <= 4 * (node_count + 2 * edge_count),
                                    "evidence and pre-mutation refresh each consume at most 2*(V+2E) for cycle validation and rerun selection"
                                );
                            }
                        },
                        || {
                            orbit_engine::test_support::with_vcs_retry_wait(
                                |_| {},
                                || complete_infrastructure(&host, &fx),
                            )
                        },
                    );
                    let allowed = matches!(case, "converging" | "source_between_limits");
                    assert_eq!(result.is_ok(), allowed, "{case}: {result:?}");
                    if case == "converging" {
                        assert_eq!(
                            work.get(),
                            4 * (node_count + 2 * edge_count),
                            "each node and edge is visited once per cycle/selection traversal"
                        );
                    }
                    assert_eq!(rerun_count(&fx), usize::from(allowed), "{case}");
                    assert_eq!(
                        pr_infrastructure_reservations(&host.history(TASK_ID))
                            .unwrap()
                            .len(),
                        usize::from(allowed),
                        "{case}"
                    );
                    assert!(fx.merge_requests().is_empty());
                });
            }
        },
    );
}

/// The completion deadline arriving while a read is in flight kills that read;
/// the run holds on the typed budget expiry instead of blaming the read.
#[test]
fn deadline_arriving_during_read_holds_instead_of_failing_the_read() {
    isolated(
        "infrastructure::bounds::deadline_arriving_during_read_holds_instead_of_failing_the_read",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let fx = fixture_with_workflow(row);
                let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                action(
                    &host,
                    "pr_open",
                    &fx.open_input(&fx.candidate, &fx.base_sha),
                )
                .unwrap();
                setup(&fx, "positive");
                let now = std::rc::Rc::new(std::cell::Cell::new(1_000_000_u64));
                let clock = std::rc::Rc::clone(&now);
                let forge = fx.forge.clone();
                let mut input = fx.complete_ungated_input();
                input["auto_fix"] = json!(true);
                input["completion"] = json!("review");
                input["max_wait_seconds"] = json!(60);
                let result = orbit_engine::test_support::with_prerequisite_clock(
                    move || clock.get(),
                    move |_, _| {
                        // After the first completed read, leave 2s of the 60s budget
                        // and hang the workflow-run read past it.
                        if !forge.join("infra-runs-hang").exists() {
                            fs::write(forge.join("infra-runs-hang"), "").unwrap();
                            now.set(1_058_000);
                        }
                    },
                    || {
                        orbit_engine::test_support::with_vcs_retry_wait(
                            |_| {},
                            || action(&host, "pr_complete", &input),
                        )
                    },
                );
                let error = result.expect_err("the hanging read outlives the deadline");
                assert!(
                    matches!(
                        &error,
                        orbit_common::OrbitError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                            message,
                            ..
                        } if message.contains("completion deadline expired")
                            && !message.contains("process timed out")
                    ),
                    "a read killed by the deadline is the typed budget expiry: {error:?}"
                );
                assert!(fx.merge_requests().is_empty());
            });
        },
    );
}

/// The deadline arriving during the prerequisite job-log read kills that read;
/// it is the typed budget expiry, like any other read the deadline ends.
#[test]
fn deadline_arriving_during_job_log_read_holds_instead_of_failing_the_read() {
    isolated(
        "infrastructure::bounds::deadline_arriving_during_job_log_read_holds_instead_of_failing_the_read",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let fx = fixture_with_workflow(row);
                let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                action(
                    &host,
                    "pr_open",
                    &fx.open_input(&fx.candidate, &fx.base_sha),
                )
                .unwrap();
                setup(&fx, "positive");
                let now = std::rc::Rc::new(std::cell::Cell::new(1_000_000_u64));
                let clock = std::rc::Rc::clone(&now);
                let forge = fx.forge.clone();
                let mut input = fx.complete_ungated_input();
                input["auto_fix"] = json!(true);
                input["completion"] = json!("review");
                input["max_wait_seconds"] = json!(60);
                let result = orbit_engine::test_support::with_prerequisite_clock(
                    move || clock.get(),
                    move |_, _| {
                        // After the first completed read, leave 2s of the 60s budget
                        // and hang the job-log read past it.
                        if !forge.join("infra-log-hang").exists() {
                            fs::write(forge.join("infra-log-hang"), "").unwrap();
                            now.set(1_058_000);
                        }
                    },
                    || {
                        orbit_engine::test_support::with_vcs_retry_wait(
                            |_| {},
                            || action(&host, "pr_complete", &input),
                        )
                    },
                );
                let error = result.expect_err("the hanging log read outlives the deadline");
                assert!(
                    matches!(
                        &error,
                        orbit_common::OrbitError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                            message,
                            ..
                        } if message.contains("completion deadline expired")
                            && !message.contains("process timed out")
                    ),
                    "a log read killed by the deadline is the typed budget expiry: {error:?}"
                );
                assert!(fx.merge_requests().is_empty());
            });
        },
    );
}

#[test]
fn prerequisite_expiry_stops_next_read_and_preserves_single_shot() {
    isolated(
        "infrastructure::bounds::prerequisite_expiry_stops_next_read_and_preserves_single_shot",
        |sandbox| {
            for case in [
                "evidence",
                "observation",
                "source",
                "revalidation",
                "lost_reply",
                "log_fallback",
                "shrinking",
            ] {
                in_fresh_row(sandbox, |row| {
                    let fx = fixture_with_workflow(row);
                    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                    action(
                        &host,
                        "pr_open",
                        &fx.open_input(&fx.candidate, &fx.base_sha),
                    )
                    .unwrap();
                    setup(
                        &fx,
                        if case == "lost_reply" {
                            "lost"
                        } else {
                            "positive"
                        },
                    );
                    if case == "observation" {
                        let response = orbit_engine::run_private_vcs_operation(
                            &orbit_common::EnvSnapshot::capture(),
                            "ci.prerequisite_evidence",
                            &json!({
                                "workspace_path": fx.repo,
                                "pr": PR_NUMBER,
                                "head_sha": fx.candidate,
                                "head_branch": BRANCH,
                                "base_branch": BASE,
                                "deadline_ms": std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap()
                                    .as_millis()
                                    as u64
                                    + 60000,
                            }),
                        )
                        .unwrap();
                        let evidence =
                            serde_json::from_value(response["evidence"].clone()).unwrap();
                        auto_fix::seed_auto_fix_history(
                            &host,
                            PR_INFRASTRUCTURE_RESERVED_EVENT,
                            &orbit_types::workflow::PrInfrastructureReservation {
                                execution: RUN_ID.into(),
                                evidence,
                            },
                        );
                    }
                    if case == "log_fallback" {
                        fs::write(fx.forge.join("infra-log"), "").unwrap();
                    }
                    // Baseline reads used for setup are not part of this completion.
                    fs::write(fx.forge.join("calls"), "").unwrap();
                    let now = std::rc::Rc::new(std::cell::Cell::new(1000_u64));
                    let clock = std::rc::Rc::clone(&now);
                    let forge = fx.forge.clone();
                    let reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
                    let observed = std::rc::Rc::clone(&reads);
                    // Each snapshot reads the pull request once, after the repository
                    // identity it reuses [ORB-25864]: the Nth PR read starts the Nth
                    // snapshot.
                    let snapshot_reads = std::rc::Rc::new(std::cell::Cell::new(0));
                    // The virtual budget is also each read's real subprocess timeout,
                    // so a slow spawn under CI contention would expire a read before
                    // the clock the case scripts does. Every case gets a budget well
                    // above any fixture latency and under the 15s per-read cap; the
                    // pre-mutation `git rev-parse` of `lost_reply` needs it most,
                    // since one slow spawn skips `gh run rerun` and makes the
                    // following observation the fourth PR read. Expiry is set only by
                    // moving the virtual clock past `deadline_ms`.
                    let max_wait_seconds: u64 = 8;
                    let budget_ms = max_wait_seconds * 1_000;
                    let deadline_ms = 1_000 + budget_ms;
                    let mut input = fx.complete_ungated_input();
                    input["auto_fix"] = json!(true);
                    input["completion"] = json!("review");
                    input["max_wait_seconds"] = json!(max_wait_seconds);
                    let result = orbit_engine::test_support::with_prerequisite_clock(
                        move || {
                            if case == "log_fallback"
                                && fs::read_to_string(forge.join("calls"))
                                    .unwrap()
                                    .lines()
                                    .any(|line| line == "run view")
                            {
                                clock.set(deadline_ms + 1);
                            }
                            clock.get()
                        },
                        move |label, timeout| {
                            if timeout == 0 {
                                return;
                            }
                            if case == "lost_reply" {
                                assert_eq!(
                                    timeout, budget_ms,
                                    "{case}: {label} keeps the virtual remainder as its process timeout, got {timeout}"
                                );
                            } else {
                                assert!(
                                    timeout <= budget_ms,
                                    "{case}: {label} receives at most the remaining completion budget, got {timeout}"
                                );
                            }
                            observed.borrow_mut().push(label.into());
                            if label == PR_READ {
                                snapshot_reads.set(snapshot_reads.get() + 1);
                            }
                            let expired = match case {
                                "evidence" | "observation" => {
                                    label == PR_READ && snapshot_reads.get() == 1
                                }
                                "source" => label == "workflow blob",
                                // Expire after the first successful read of pre-mutation observation.
                                "revalidation" => label == PR_READ && snapshot_reads.get() == 2,
                                "lost_reply" => label == PR_READ && snapshot_reads.get() == 4,
                                _ => false,
                            };
                            if expired {
                                now.set(deadline_ms + 1);
                            } else if case == "shrinking" {
                                assert_eq!(
                                    timeout,
                                    deadline_ms - now.get(),
                                    "each successive request shrinks with the same absolute budget"
                                );
                                now.set(now.get() + budget_ms / 10);
                            }
                        },
                        || {
                            orbit_engine::test_support::with_vcs_retry_wait(
                                |_| {},
                                || action(&host, "pr_complete", &input),
                            )
                        },
                    );
                    let error = result.expect_err(case);
                    if matches!(case, "evidence" | "observation") {
                        assert!(
                            matches!(
                                &error,
                                orbit_common::OrbitError::DeliveryRefused {
                                    refusal: orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                                    message,
                                    ..
                                } if message.contains("auto_fix_stopped")
                            ),
                            "{case}: expected typed infrastructure deadline hold with stop diagnostic, got {error}; reads={:?}",
                            reads.borrow()
                        );
                    } else {
                        assert!(
                            error.to_string().contains("deadline"),
                            "{case}: {error}; reads={:?}",
                            reads.borrow()
                        );
                    }
                    let calls = fs::read_to_string(fx.forge.join("calls")).unwrap();
                    if matches!(case, "evidence" | "observation") {
                        assert!(
                            !calls
                                .lines()
                                .any(|line| line.starts_with("api repos/{owner}/{repo}/rules/")),
                            "expiry after the PR read forbids the next policy read"
                        );
                    }
                    if matches!(
                        case,
                        "evidence" | "observation" | "revalidation" | "lost_reply"
                    ) {
                        assert_eq!(
                            reads.borrow().last().map(String::as_str),
                            Some(PR_READ),
                            "expiry forbids every subsequent read"
                        );
                        let expected = match case {
                            "revalidation" => 2,
                            "lost_reply" => 4,
                            _ => 1,
                        };
                        assert_eq!(
                            calls
                                .lines()
                                .filter(|line| *line == "api repos/{owner}/{repo}/pulls/42")
                                .count(),
                            expected,
                            "no next PR read after expiry: {case}"
                        );
                    }
                    if case == "source" {
                        assert_eq!(
                            reads.borrow().last().map(String::as_str),
                            Some("workflow blob"),
                            "expiry forbids starting git show"
                        );
                    }
                    if case == "log_fallback" {
                        assert_eq!(
                            calls.lines().filter(|line| *line == "run view").count(),
                            1,
                            "expired log read launches no fallback"
                        );
                    }
                    assert_eq!(
                        rerun_count(&fx),
                        usize::from(case == "lost_reply"),
                        "{case}: {calls}"
                    );
                    assert_eq!(
                        pr_infrastructure_reservations(&host.history(TASK_ID))
                            .unwrap()
                            .len(),
                        usize::from(matches!(
                            case,
                            "observation" | "revalidation" | "lost_reply"
                        )),
                        "{case}"
                    );
                    assert!(fx.merge_requests().is_empty());
                });
            }
        },
    );
}

#[test]
fn infrastructure_deadline_refusal_keeps_type_and_unreadable_forge_holds() {
    struct CompletionDeadlineHost {
        checks: std::sync::atomic::AtomicUsize,
        clock: std::sync::Arc<std::sync::atomic::AtomicU64>,
        fail_read: bool,
    }

    impl_test_host! { impl Dispatch for CompletionDeadlineHost {} }

    impl_test_host! {
        impl HostEnvironment for CompletionDeadlineHost {
            fn run_private_vcs_operation(
                &self,
                operation: &str,
                input: Value,
            ) -> Result<Value, orbit_common::OrbitError> {
                match operation {
                    "pr.status" => Ok(json!({"pull_request": {
                        "number": 42,
                        "state": "OPEN",
                        "headRefOid": "candidate",
                        "mergeStateStatus": "BLOCKED",
                        "reviewDecision": "APPROVED",
                        "statusCheckRollup": [{
                            "name": "optional-check",
                            "status": "COMPLETED",
                            "conclusion": "FAILURE"
                        }]
                    }})),
                    "pr.required_checks" => {
                        let read = self
                            .checks
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            + 1;
                        if read == 1 {
                            return Ok(json!({"pull_request": {
                                "headRefOid": "candidate",
                                "commits": {"nodes": [{"commit": {
                                    "oid": "candidate",
                                    "statusCheckRollup": null
                                }}]}
                            }}));
                        }
                        self.clock
                            .store(2_000_000, std::sync::atomic::Ordering::SeqCst);
                        if self.fail_read {
                            use orbit_common::PrivateVcsFailureClass;

                            return Err(orbit_common::OrbitError::PrivateVcs(Box::new(
                                orbit_common::PrivateVcsFailure {
                                    operation: "PR required checks".into(),
                                    class: PrivateVcsFailureClass::TransientObservation,
                                    message: "private automation VCS PR required checks failed: \
                                              error connecting to api.github.com"
                                        .into(),
                                    read_throttle: None,
                                },
                            )));
                        }
                        orbit_engine::run_private_vcs_operation(
                            &orbit_common::EnvSnapshot::capture(),
                            operation,
                            &input,
                        )
                    }
                    _ => panic!("unexpected private VCS operation: {operation}"),
                }
            }
        }
    }

    impl_test_host! { impl RuntimeHostRunSettings for CompletionDeadlineHost {} }

    impl_test_host! {
        impl RunLifecycle for CompletionDeadlineHost {
            fn get_task(
                &self,
                _task_id: &str,
            ) -> Result<orbit_types::task::Task, orbit_common::OrbitError> {
                Ok(crate::pr_landing::task(crate::pr_landing::TaskStatus::Review))
            }

            fn get_job_run(
                &self,
                _run_id: &str,
            ) -> Result<Option<orbit_types::workflow::JobRun>, orbit_common::OrbitError> {
                Ok(None)
            }
        }
    }

    impl_test_host! { impl Recovery for CompletionDeadlineHost {} }

    impl_test_host! { impl ReviewGate for CompletionDeadlineHost {} }

    for (fail_read, expected_failure) in [(false, false), (true, true)] {
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
        let host = CompletionDeadlineHost {
            checks: std::sync::atomic::AtomicUsize::new(0),
            clock: std::sync::Arc::clone(&clock),
            fail_read,
        };
        let input = json!({
            "workspace_path": std::env::current_dir().unwrap(),
            "job_run_id": crate::pr_landing::RUN_ID,
            "completed_task_ids": [crate::pr_landing::TASK_ID],
            "pr_number": "42",
            "max_wait_seconds": 60,
            "auto_fix": true,
            "completion": "review"
        });
        let result = orbit_engine::test_support::with_prerequisite_clock(
            move || clock.load(std::sync::atomic::Ordering::SeqCst),
            |_, _| {},
            || {
                orbit_engine::execute_deterministic_action(
                    &host,
                    "pr_complete",
                    &json!({}),
                    &input,
                    false,
                    &std::collections::HashMap::new(),
                    None,
                )
            },
        );
        assert_eq!(host.checks.load(std::sync::atomic::Ordering::SeqCst), 2);
        if expected_failure {
            // [ORB-19430] Nothing was mutated, so the run holds on the
            // unreadable forge, not on the budget, and keeps the provider text.
            assert!(
                matches!(
                    &result,
                    Err(orbit_common::OrbitError::DeliveryRefused {
                        refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                        message,
                        ..
                    }) if message.contains("its required checks could not be read")
                        && message.contains("error connecting to api.github.com")
                ),
                "a transport read failure after the deadline holds as an unreadable forge, not \
                 an expired budget: {result:?}"
            );
        } else {
            assert!(
                matches!(
                    &result,
                    Err(orbit_common::OrbitError::DeliveryRefused {
                        refusal: orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                        message,
                        ..
                    }) if message.contains("auto_fix_stopped")
                ),
                "a read refused before starting after expiry must remain a typed hold: {result:?}"
            );
        }
    }
}

/// ORB-26140: a quota refusal that meets the spent completion budget is the
/// typed `CompletionBudgetExpired` and is not counted in the host record, so
/// the outcome agrees with the record.
#[test]
fn quota_refusal_meeting_a_spent_budget_expires_the_read_uncounted() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};

    isolated(
        "infrastructure::bounds::quota_refusal_meeting_a_spent_budget_expires_the_read_uncounted",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let fx = fixture_with_workflow(row);
                let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                action(
                    &host,
                    "pr_open",
                    &fx.open_input(&fx.candidate, &fx.base_sha),
                )
                .unwrap();
                setup(&fx, "positive");
                let reset = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 1800;
                fs::write(
                    fx.forge.join("infra-rate-limit"),
                    json!({"resources":{
                        "core":{"limit":5000,"remaining":0,"reset":reset},
                        "graphql":{"limit":5000,"remaining":4000,"reset":reset}
                    }})
                    .to_string(),
                )
                .unwrap();
                let records = tempfile::TempDir::new().unwrap();
                let store = GithubQuotaStore::new(records.path().to_path_buf());
                let policy = GithubQuotaPolicy::default();
                let mut input = fx.complete_ungated_input();
                input["auto_fix"] = json!(true);
                input["completion"] = json!("review");
                input["max_wait_seconds"] = json!(60);
                // The deadline crosses right after the exhausted core quota's
                // refusal is decided. Armed last: the skewed clock stays on
                // this thread afterwards.
                github_quota::advance_deadline_clock_after_next_refusal_decision(
                    std::time::Duration::from_secs(120),
                );
                let result = orbit_engine::test_support::with_prerequisite_clock(
                    || 1_000,
                    |_, _| {},
                    || {
                        github_quota::with_scoped_guard(store.clone(), policy, || {
                            orbit_engine::test_support::with_vcs_retry_wait(
                                |_| {},
                                || action(&host, "pr_complete", &input),
                            )
                        })
                    },
                );
                let error = result.expect_err("a refusal met by a spent budget expires");
                assert!(
                    matches!(
                        &error,
                        orbit_common::OrbitError::DeliveryRefused {
                            refusal:
                                orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                            ..
                        }
                    ),
                    "expected CompletionBudgetExpired, got {error:?}"
                );
                let account = fs::read_dir(records.path())
                    .unwrap()
                    .filter_map(|entry| {
                        let path = entry.ok()?.path();
                        (path.extension()? == "json")
                            .then(|| path.file_stem()?.to_str().map(str::to_owned))?
                    })
                    .next()
                    .expect("the admission wrote a quota record");
                let refused = store
                    .status(&policy, &account, reset - 1800)
                    .resources
                    .into_iter()
                    .find(|resource| resource.resource == github_quota::RESOURCE_CORE)
                    .expect("core status")
                    .refused;
                assert_eq!(
                    (refused.delivery, refused.background),
                    (0, 0),
                    "a refusal delivered as an expiry must not be counted"
                );
            });
        },
    );
}

/// ORB-25934: a slow `api rate_limit` quota probe is bounded by the caller's
/// remaining deadline instead of 15 s, prevents spawning the original request
/// once the budget expires, and preserves `CompletionBudgetExpired` on both
/// `Deadline::execute` and the `ci_job_log` guard.
#[test]
fn slow_quota_probe_exhausting_budget_prevents_spawn_and_preserves_deadline() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};

    isolated(
        "infrastructure::bounds::slow_quota_probe_exhausting_budget_prevents_spawn_and_preserves_deadline",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let fx = fixture_with_workflow(row);
                let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                action(
                    &host,
                    "pr_open",
                    &fx.open_input(&fx.candidate, &fx.base_sha),
                )
                .unwrap();
                setup(&fx, "positive");
                fs::write(fx.forge.join("infra-rate-limit-hang"), "").unwrap();

                // 1) Completion `Deadline::execute` (via `pr_complete` -> `pr.status`).
                fs::write(fx.forge.join("calls"), "").unwrap();
                let records_deadline = tempfile::TempDir::new().unwrap();
                let store_deadline = GithubQuotaStore::new(records_deadline.path().to_path_buf());
                let policy = GithubQuotaPolicy::default();
                let now_ms = std::rc::Rc::new(std::cell::Cell::new(1_000_u64));
                let clock_now = std::rc::Rc::clone(&now_ms);
                let clock_calls = std::rc::Rc::new(std::cell::Cell::new(0_u32));
                let probe_seen = std::rc::Rc::new(std::cell::Cell::new(false));
                let observed = std::rc::Rc::clone(&probe_seen);
                let probe_now = std::rc::Rc::clone(&now_ms);
                let mut input = fx.complete_ungated_input();
                input["auto_fix"] = json!(true);
                input["completion"] = json!("review");
                input["max_wait_seconds"] = json!(1);
                let started = std::time::Instant::now();
                let result = orbit_engine::test_support::with_prerequisite_clock(
                    move || {
                        let call = clock_calls.get();
                        clock_calls.set(call + 1);
                        if call == 0 {
                            clock_now.get()
                        } else {
                            // Leave 80 ms of the 1 s completion budget on the
                            // first read; once the simulated probe fires,
                            // `probe_now` advances to the 2,000 ms deadline.
                            clock_now.get().max(1_920)
                        }
                    },
                    |_, _| {},
                    || {
                        github_quota::with_simulated_clipped_probe(
                            move |probe| {
                                assert_eq!(probe.args, ["api", "rate_limit"]);
                                assert_eq!(probe.timeout_ms, Some(80));
                                observed.set(true);
                                probe_now.set(2_000);
                            },
                            || {
                                github_quota::with_scoped_guard(store_deadline, policy, || {
                                    orbit_engine::test_support::with_vcs_retry_wait(
                                        |_| {},
                                        || action(&host, "pr_complete", &input),
                                    )
                                })
                            },
                        )
                    },
                );
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(2),
                    "slow quota probe must be bounded by the 80 ms remaining deadline, took {:?}",
                    started.elapsed()
                );
                assert!(
                    probe_seen.get(),
                    "quota refresh must attempt the rate-limit probe"
                );
                let error = result.expect_err("slow quota probe exhausting budget must expire");
                assert!(
                    matches!(
                        &error,
                        orbit_common::OrbitError::DeliveryRefused {
                            refusal:
                                orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                            ..
                        }
                    ),
                    "expected CompletionBudgetExpired, got {error:?}"
                );
                let calls = fs::read_to_string(fx.forge.join("calls")).unwrap();
                assert_eq!(
                    calls.lines().collect::<Vec<_>>(),
                    Vec::<&str>::new(),
                    "expired quota probe must prevent spawning the original pr view"
                );

                // 2) `ci_job_log` guard (`jobs.rs`).
                fs::write(fx.forge.join("calls"), "").unwrap();
                let records_log = tempfile::TempDir::new().unwrap();
                let store_log = GithubQuotaStore::new(records_log.path().to_path_buf());
                let log_now = std::rc::Rc::new(std::cell::Cell::new(1_000_u64));
                let log_clock = std::rc::Rc::clone(&log_now);
                let log_probe_seen = std::rc::Rc::new(std::cell::Cell::new(false));
                let log_observed = std::rc::Rc::clone(&log_probe_seen);
                let log_probe_now = std::rc::Rc::clone(&log_now);
                let started = std::time::Instant::now();
                let log_result = orbit_engine::test_support::with_prerequisite_clock(
                    move || log_clock.get(),
                    |_, _| {},
                    || {
                        github_quota::with_simulated_clipped_probe(
                            move |probe| {
                                assert_eq!(probe.args, ["api", "rate_limit"]);
                                assert_eq!(probe.timeout_ms, Some(80));
                                log_observed.set(true);
                                log_probe_now.set(1_080);
                            },
                            || {
                                github_quota::with_scoped_guard(store_log, policy, || {
                                    orbit_engine::run_private_vcs_operation(
                                        &orbit_common::EnvSnapshot::capture(),
                                        "ci.job_log",
                                        &json!({
                                            "workspace_path": fx.repo,
                                            "run_id": "700",
                                            "job_id": "1100",
                                            "deadline_ms": 1_080_u64,
                                        }),
                                    )
                                })
                            },
                        )
                    },
                );
                assert!(
                    started.elapsed() < std::time::Duration::from_secs(2),
                    "log guard probe must be bounded by the 80 ms deadline, took {:?}",
                    started.elapsed()
                );
                assert!(
                    log_probe_seen.get(),
                    "quota refresh must attempt the rate-limit probe"
                );
                let log_error = log_result.expect_err("slow quota probe in ci_job_log must expire");
                assert!(
                    matches!(
                        &log_error,
                        orbit_common::OrbitError::DeliveryRefused {
                            refusal:
                                orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                            ..
                        }
                    ),
                    "expected CompletionBudgetExpired from ci_job_log, got {log_error:?}"
                );
                let calls = fs::read_to_string(fx.forge.join("calls")).unwrap();
                assert_eq!(
                    calls.lines().collect::<Vec<_>>(),
                    Vec::<&str>::new(),
                    "expired quota probe must prevent spawning gh run view --log"
                );
            });
        },
    );
}

/// A timed-out per-job fallback log remains a typed process timeout through
/// `ci.job_log`, even when its completion budget still has time left.
#[cfg(unix)]
#[test]
fn ci_job_log_preserves_timed_out_fallback_job_log() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::TempDir::new().unwrap();
    let bin = scratch.path().join("bin");
    let home = scratch.path().join("home");
    let workspace = scratch.path().join("workspace");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let calls = scratch.path().join("calls");
    let gh = bin.join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{}'\n\
             case \"$*\" in\n\
               *--log-failed*) exit 0 ;;\n\
               *--json*) printf '%s\\n' '{{\"databaseId\":700,\"url\":\"https://github.com/orbit/test/actions/runs/700\",\"jobs\":[{{\"databaseId\":9,\"name\":\"first\",\"status\":\"completed\",\"conclusion\":\"failure\",\"steps\":[]}},{{\"databaseId\":10,\"name\":\"second\",\"status\":\"completed\",\"conclusion\":\"failure\",\"steps\":[]}}]}}'; exit 0 ;;\n\
               *actions/jobs/9/logs*) sleep 30; exit 0 ;;\n\
               *actions/jobs/10/logs*) echo 'later job log'; exit 0 ;;\n\
               *) echo '{{}}'; exit 0 ;;\n\
             esac\n",
            calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let env = orbit_common::EnvSnapshot::from_vars([
        ("HOME", home.to_string_lossy().into_owned()),
        ("PATH", format!("{}:/usr/bin:/bin", bin.to_string_lossy())),
        ("GH_TOKEN", "fixture-token".to_string()),
    ]);

    let result = orbit_engine::test_support::with_prerequisite_clock(
        || 1_000,
        |_, _| {},
        || {
            orbit_engine::run_private_vcs_operation(
                &env,
                "ci.job_log",
                &json!({
                    "workspace_path": workspace,
                    "run_id": "700",
                    "job_id": "9",
                    "deadline_ms": 16_000_u64,
                }),
            )
        },
    );
    assert!(
        matches!(
            &result,
            Err(orbit_common::OrbitError::ProcessTimeout { .. })
        ),
        "ci.job_log must preserve the timed-out fallback read: {result:?}"
    );
    let calls = fs::read_to_string(calls).unwrap();
    let job_log_calls: Vec<_> = calls
        .lines()
        .filter(|call| call.contains("actions/jobs/") && call.ends_with("/logs"))
        .collect();
    assert_eq!(
        job_log_calls,
        ["api --method GET repos/{owner}/{repo}/actions/jobs/9/logs"],
        "a timed-out fallback must not spawn another job-log child"
    );
}

/// Delivery completion (`pr.status` via `Deadline::execute` -> `run_vcs_process_within`
/// and `ci.job_log` via `read_run_log_guarded`) bounds GitHub App lock acquisition,
/// both mint requests and 401 refresh to the remaining completion deadline, returning
/// `CompletionBudgetExpired` without starting another request or child.
#[cfg(unix)]
#[test]
fn app_token_acquisition_and_401_refresh_respect_completion_deadline() {
    use orbit_common::env::GithubApp;
    use orbit_common::fs::io::{FileLockOptions, hold_exclusive_file_lock_options};
    use orbit_tools::github_auth::app::{seed_installation_cache, with_api_base};
    use orbit_tools::github_quota::with_fixed_clock;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    let assert_completion_expired = |res: Result<Value, orbit_common::OrbitError>, label: &str| {
        let error = res.expect_err(label);
        assert!(
            matches!(
                &error,
                orbit_common::OrbitError::DeliveryRefused {
                    refusal: orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                    ..
                }
            ),
            "{label}: expected CompletionBudgetExpired, got {error:?}"
        );
    };

    let scratch = tempfile::TempDir::new().unwrap();
    let global_dir = scratch.path().join("global");
    let app_dir = global_dir.join("state/github-app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let key_path = scratch.path().join("app.pem");
    fs::write(&key_path, TEST_KEY).unwrap();
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
    let app = GithubApp {
        client_id: "Iv1.test".into(),
        installation_id: 99,
        private_key: key_path,
        global_dir,
    };
    let cache_path = app_dir.join("installation-99.json");
    let calls = scratch.path().join("calls");
    let gh = scratch.path().join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
             if [ \"$GH_TOKEN\" = stale-token ]; then\n\
               echo 'gh: Bad credentials (HTTP 401)' >&2\n\
               exit 1\n\
             fi\n\
             printf '%s\\n' '{{\"number\":42,\"state\":\"OPEN\",\"isDraft\":false,\"headRefOid\":\"abc\",\"baseRefName\":\"main\",\"url\":\"https://github.com/o/r/pull/42\"}}'\n",
            calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let app_env = orbit_common::EnvSnapshot::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
    ])
    .with_github(Some(app.clone()), Some("test"));

    // 1) Contended refresh lock bounds both pr.status (run_vcs_process_within)
    //    and ci.job_log (read_run_log_guarded) to 100 ms and preserves CompletionBudgetExpired.
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let lock_path = cache_path.clone();
    let holder = std::thread::spawn(move || {
        let _lock = hold_exclusive_file_lock_options(
            &lock_path,
            "contending app refresh",
            FileLockOptions::default(),
        )
        .unwrap();
        ready_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(30));
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let started = Instant::now();
    let status_res = orbit_engine::test_support::with_prerequisite_clock(
        || 1_000,
        |_, _| {},
        || {
            orbit_engine::run_private_vcs_operation(
                &app_env,
                "pr.status",
                &json!({
                    "workspace_path": scratch.path(),
                    "pr": "42",
                    "identity_only": true,
                    "deadline_ms": 1_100_u64,
                }),
            )
        },
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "contended lock in pr.status exceeded 100 ms deadline: {:?}",
        started.elapsed()
    );
    assert_completion_expired(status_res, "pr.status contended lock");

    let started = Instant::now();
    let log_res = orbit_engine::test_support::with_prerequisite_clock(
        || 1_000,
        |_, _| {},
        || {
            orbit_engine::run_private_vcs_operation(
                &app_env,
                "ci.job_log",
                &json!({
                    "workspace_path": scratch.path(),
                    "run_id": "700",
                    "job_id": "1100",
                    "deadline_ms": 1_100_u64,
                }),
            )
        },
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "contended lock in ci.job_log exceeded 100 ms deadline: {:?}",
        started.elapsed()
    );
    assert_completion_expired(log_res, "ci.job_log contended lock");
    drop(release_tx);
    holder.join().unwrap();
    assert!(
        !calls.exists(),
        "contended lock expiry must not spawn gh on either completion path"
    );

    // 2) 401 refresh after a stale cached token with a hanging GET /app stays inside
    //    the completion deadline, skips POST /access_tokens and spawns no retry child.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let api_url = format!("http://{}", listener.local_addr().unwrap());
    let routes = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&routes);
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        loop {
            if !matches!(stop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                break;
            }
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0_u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let line = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            recorded.lock().unwrap().push(line);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
            let mut eof = [0_u8; 1];
            loop {
                if !matches!(stop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    break;
                }
                match stream.read(&mut eof) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.flush();
        }
    });

    // The monotonic deadline clock stays frozen while the stub `gh` children
    // spawn, so CPU scheduling delay cannot consume the refresh budget before
    // the hanging `GET /app` is recorded. The real transport timeout still
    // bounds the hang, and the 1 s budget keeps it well below the 2 s guard.
    seed_installation_cache(&app, "stale-token").unwrap();
    let started = Instant::now();
    let retry_status = with_fixed_clock(|| {
        orbit_engine::test_support::with_prerequisite_clock(
            || 1_000,
            |_, _| {},
            || {
                with_api_base(&api_url, || {
                    orbit_engine::run_private_vcs_operation(
                        &app_env,
                        "pr.status",
                        &json!({
                            "workspace_path": scratch.path(),
                            "pr": "42",
                            "identity_only": true,
                            "deadline_ms": 2_000_u64,
                        }),
                    )
                })
            },
        )
    });
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "401 refresh in pr.status exceeded 1000 ms deadline: {:?}",
        started.elapsed()
    );
    assert_completion_expired(retry_status, "pr.status 401 refresh timeout");
    assert_eq!(
        *routes.lock().unwrap(),
        vec!["GET /app".to_string()],
        "hanging GET /app must not start POST /access_tokens"
    );
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "stale-token\n",
        "exhausted 401 refresh must not spawn a retry child"
    );

    routes.lock().unwrap().clear();
    fs::write(&calls, "").unwrap();
    seed_installation_cache(&app, "stale-token").unwrap();
    let started = Instant::now();
    let retry_log = with_fixed_clock(|| {
        orbit_engine::test_support::with_prerequisite_clock(
            || 1_000,
            |_, _| {},
            || {
                with_api_base(&api_url, || {
                    orbit_engine::run_private_vcs_operation(
                        &app_env,
                        "ci.job_log",
                        &json!({
                            "workspace_path": scratch.path(),
                            "run_id": "700",
                            "job_id": "1100",
                            "deadline_ms": 2_000_u64,
                        }),
                    )
                })
            },
        )
    });
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "401 refresh in ci.job_log exceeded 1000 ms deadline: {:?}",
        started.elapsed()
    );
    assert_completion_expired(retry_log, "ci.job_log 401 refresh timeout");
    assert_eq!(*routes.lock().unwrap(), vec!["GET /app".to_string()]);
    assert_eq!(fs::read_to_string(&calls).unwrap(), "stale-token\n");

    // Empty primary output reaches each fallback read. A 401 there must not
    // be flattened into an unreadable-log answer or start a replacement gh.
    for (target, deadline, cap_timeout) in [
        ("metadata", 2_000_u64, false),
        ("job", 2_000_u64, false),
        ("job", 31_000_u64, true),
    ] {
        routes.lock().unwrap().clear();
        fs::write(&calls, "").unwrap();
        seed_installation_cache(&app, "stale-token").unwrap();
        let lock_request = scratch.path().join("lock-request");
        let lock_ready = scratch.path().join("lock-ready");
        let (release_cap, cap_holder) = if cap_timeout {
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&lock_ready)
                    .status()
                    .unwrap()
                    .success()
            );
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let lock_path = cache_path.clone();
            let request = lock_request.clone();
            let ready = lock_ready.clone();
            let holder = std::thread::spawn(move || {
                let wait_until = Instant::now() + Duration::from_secs(10);
                while !request.exists() {
                    assert!(
                        Instant::now() < wait_until,
                        "fallback gh did not request the lock"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                let _lock = hold_exclusive_file_lock_options(
                    &lock_path,
                    "fallback refresh",
                    FileLockOptions::default(),
                )
                .unwrap();
                fs::write(ready, "ready").unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
            });
            (Some(release_tx), Some(holder))
        } else {
            (None, None)
        };
        fs::write(
            &gh,
            format!(
                "#!/bin/sh\nprintf '%s %s %s\\n' \"$1\" \"$2\" \"$GH_TOKEN\" >> '{}'\n\
                 case \"$*\" in\n\
                 *--log-failed*) exit 0 ;;\n\
                 *--json*) if [ '{}' = metadata ]; then echo 'gh: Bad credentials (HTTP 401)' >&2; exit 1; fi; \
                 printf '%s\\n' '{{\"databaseId\":700,\"jobs\":[{{\"databaseId\":1100,\"name\":\"test\",\"status\":\"completed\",\"conclusion\":\"failure\"}}]}}' ;;\n\
                 *) if [ '{}' = true ]; then : > '{}'; read -r ready < '{}'; fi; echo 'gh: Bad credentials (HTTP 401)' >&2; exit 1 ;;\n\
                 esac\n",
                calls.display(), target, cap_timeout, lock_request.display(), lock_ready.display()
            ),
        )
        .unwrap();
        // Same frozen-clock reasoning as the 401 refresh cases above: up to
        // three stub `gh` spawns precede the refresh, so scheduling delay must
        // not consume the shared completion budget before `GET /app`.
        let result = with_fixed_clock(|| {
            orbit_engine::test_support::with_prerequisite_clock(
                || 1_000,
                |_, _| {},
                || {
                    with_api_base(&api_url, || {
                        orbit_engine::run_private_vcs_operation(
                            &app_env,
                            "ci.job_log",
                            &json!({
                                "workspace_path": scratch.path(), "run_id": "700", "job_id": "1100",
                                "deadline_ms": deadline,
                            }),
                        )
                    })
                },
            )
        });
        drop(release_cap);
        if let Some(holder) = cap_holder {
            holder.join().unwrap();
        }
        if cap_timeout {
            assert!(
                matches!(result, Err(orbit_common::OrbitError::ProcessTimeout { .. })),
                "per-read cap must remain a process timeout: {result:?}"
            );
        } else {
            assert_completion_expired(result, target);
        }
        assert_eq!(
            *routes.lock().unwrap(),
            if cap_timeout {
                vec![]
            } else {
                vec!["GET /app".to_string()]
            }
        );
        let calls_text = fs::read_to_string(&calls).unwrap();
        assert_eq!(
            calls_text.lines().count(),
            if target == "metadata" { 2 } else { 3 },
            "no replacement gh child: {calls_text}"
        );
        assert!(
            calls_text.lines().all(|line| line.ends_with("stale-token")),
            "{calls_text}"
        );
        if !cap_timeout {
            routes.lock().unwrap().clear();
            fs::write(&calls, "").unwrap();
            seed_installation_cache(&app, "stale-token").unwrap();
            let mut requests = orbit_tools::github_cli::RunLogRequests::from_input(
                &json!({"run": "700", "job": "1100", "scope": "failed"}),
            )
            .unwrap();
            // A 1 s per-read cap keeps the same ProcessTimeout shape with room
            // for loaded stub spawns; the frozen clock keeps the refresh
            // dispatch itself off the scheduling delay.
            requests.run_log.timeout_ms = Some(1_000);
            requests.run_view.timeout_ms = Some(1_000);
            let public_result = with_fixed_clock(|| {
                with_api_base(&api_url, || {
                    orbit_tools::github_cli::read_run_log_guarded(
                        &app_env,
                        &requests,
                        orbit_tools::github_cli::LogReadBounds::new(4096),
                        None,
                        &|request| orbit_tools::github_auth::bind_gh_environment(&app_env, request),
                    )
                })
            });
            assert!(matches!(
                public_result,
                Err(orbit_common::OrbitError::ProcessTimeout { .. })
            ));
            assert_eq!(*routes.lock().unwrap(), vec!["GET /app".to_string()]);
            assert_eq!(
                fs::read_to_string(&calls).unwrap().lines().count(),
                if target == "metadata" { 2 } else { 3 }
            );
        }
    }

    let _ = stop_tx.send(());
    server.join().unwrap();
}

/// A 401 refresh succeeds and `guarded_log_read` retries with a timeout shrunk
/// below the per-read cap. A kill at that smaller cap, while completion budget
/// remains, stays a process timeout; once the deadline has arrived it is the
/// typed expiry.
#[cfg(unix)]
#[test]
fn job_log_retry_after_401_refresh_keeps_per_read_timeout_while_budget_remains() {
    use orbit_common::env::GithubApp;
    use orbit_tools::github_auth::app::{seed_installation_cache, with_api_base};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    let scratch = tempfile::TempDir::new().unwrap();
    let global_dir = scratch.path().join("global");
    let app_dir = global_dir.join("state/github-app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let key_path = scratch.path().join("app.pem");
    fs::write(&key_path, TEST_KEY).unwrap();
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
    let app = GithubApp {
        client_id: "Iv1.test".into(),
        installation_id: 99,
        private_key: key_path,
        global_dir,
    };
    let calls = scratch.path().join("calls");
    let gh = scratch.path().join("gh");
    // The stale token is rejected; the refreshed token's child hangs until the
    // per-read timeout kills it.
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
             if [ \"$GH_TOKEN\" = stale-token ]; then\n\
               echo 'gh: Bad credentials (HTTP 401)' >&2\n\
               exit 1\n\
             fi\n\
             exec sleep 60\n",
            calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let app_env = orbit_common::EnvSnapshot::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
    ])
    .with_github(Some(app.clone()), Some("test"));

    // Fake App API: identity and a successful mint. Minting moves the shared
    // completion clock when `mint_clock` is set, so a case can spend the budget
    // during the refresh.
    let clock = Arc::new(AtomicU64::new(1_000));
    let mint_clock = Arc::new(Mutex::new(None::<u64>));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let api_url = format!("http://{}", listener.local_addr().unwrap());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let server_clock = Arc::clone(&clock);
    let server_mint_clock = Arc::clone(&mint_clock);
    let server = std::thread::spawn(move || {
        loop {
            if !matches!(stop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                break;
            }
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0_u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]);
            let route = head
                .lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            let (status, body) = if route == "GET /app" {
                ("200 OK", r#"{"slug":"orbit-test"}"#.to_string())
            } else if route.ends_with("/access_tokens") {
                if let Some(now) = *server_mint_clock.lock().unwrap() {
                    server_clock.store(now, Ordering::SeqCst);
                }
                (
                    "201 Created",
                    json!({
                        "token": "fresh-token",
                        "expires_at": "2099-01-01T00:00:00Z",
                        "permissions": {},
                        "repository_selection": "all",
                    })
                    .to_string(),
                )
            } else {
                ("404 Not Found", r#"{"message":"unexpected"}"#.to_string())
            };
            let date = chrono::Utc::now().to_rfc2822();
            let response = format!(
                "HTTP/1.1 {status}\r\nDate: {date}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    let run_log = |app_env: &orbit_common::EnvSnapshot| {
        let read_clock = Arc::clone(&clock);
        orbit_engine::test_support::with_prerequisite_clock(
            move || read_clock.load(Ordering::SeqCst),
            |_, _| {},
            || {
                with_api_base(&api_url, || {
                    orbit_engine::run_private_vcs_operation(
                        app_env,
                        "ci.job_log",
                        &json!({
                            "workspace_path": scratch.path(),
                            "run_id": "700",
                            "job_id": "1100",
                            "deadline_ms": 31_000_u64,
                        }),
                    )
                })
            },
        )
    };

    // Budget remains (30 s left, one 15 s read): the retry child, capped just
    // below the per-read cap by the refresh, times out as a process timeout.
    seed_installation_cache(&app, "stale-token").unwrap();
    let result = run_log(&app_env);
    assert!(
        matches!(result, Err(orbit_common::OrbitError::ProcessTimeout { .. })),
        "per-read cap on the retry must stay a process timeout: {result:?}"
    );
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "stale-token\nfresh-token\n",
        "the refresh must start exactly one replacement child"
    );

    // The refresh spends the completion budget: no replacement child starts and
    // the typed expiry is preserved.
    fs::write(&calls, "").unwrap();
    clock.store(1_000, Ordering::SeqCst);
    *mint_clock.lock().unwrap() = Some(31_000);
    seed_installation_cache(&app, "stale-token").unwrap();
    let result = run_log(&app_env);
    let error = result.expect_err("exhausted deadline must refuse");
    assert!(
        matches!(
            &error,
            orbit_common::OrbitError::DeliveryRefused {
                refusal: orbit_types::workflow::DeliveryRefusal::CompletionBudgetExpired,
                ..
            }
        ),
        "expected CompletionBudgetExpired, got {error:?}"
    );
    assert_eq!(fs::read_to_string(&calls).unwrap(), "stale-token\n");

    let _ = stop_tx.send(());
    server.join().unwrap();
}

/// Delivery's bounded retry (`pr.status` -> `Deadline::execute` ->
/// `run_vcs_process_within` -> `run_bound_retry_by_deadline`) evicts a
/// replacement App token after a second HTTP 401 without a third spawn, while
/// preserving a concurrent newer credential or a non-401 failure's cache entry.
#[cfg(unix)]
#[test]
fn pr_status_bounded_retry_evicts_rejected_replacement_without_removing_other_credential() {
    use orbit_common::env::GithubApp;
    use orbit_tools::github_auth::app::seed_installation_cache;
    use std::os::unix::fs::PermissionsExt;

    let cases = [
        (
            "second 401 evicts replacement token B",
            "gh: Bad credentials (HTTP 401)",
            None,
            None,
        ),
        (
            "second 401 preserves concurrent credential C",
            "gh: Bad credentials (HTTP 401)",
            Some("token-c"),
            Some("token-c"),
        ),
        (
            "second 403 preserves replacement token B",
            "gh: Resource not accessible by integration (HTTP 403)",
            None,
            Some("token-b"),
        ),
        (
            "second 502 preserves replacement token B",
            "HTTP 502: Bad Gateway",
            None,
            Some("token-b"),
        ),
    ];

    for (label, second_diagnostic, swap_to_c, expected_cached) in cases {
        let scratch = tempfile::TempDir::new().unwrap();
        let global_dir = scratch.path().join("global");
        let app_dir = global_dir.join("state/github-app");
        fs::create_dir_all(&app_dir).unwrap();
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let app = GithubApp {
            client_id: "Iv1.test".into(),
            installation_id: 99,
            private_key: scratch.path().join("unused.pem"),
            global_dir,
        };
        let cache_path = app_dir.join("installation-99.json");
        let record_b = scratch.path().join("record-b");
        let record_c = scratch.path().join("record-c");
        let calls = scratch.path().join("calls");

        seed_installation_cache(&app, "token-b").unwrap();
        fs::copy(&cache_path, &record_b).unwrap();
        if let Some(token_c) = swap_to_c {
            seed_installation_cache(&app, token_c).unwrap();
            fs::copy(&cache_path, &record_c).unwrap();
        }
        seed_installation_cache(&app, "token-a").unwrap();

        let swap_c_cmd = if swap_to_c.is_some() {
            format!("cp '{}' '{}'\n", record_c.display(), cache_path.display())
        } else {
            String::new()
        };
        let gh = scratch.path().join("gh");
        fs::write(
            &gh,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
                 if [ \"$GH_TOKEN\" = token-a ]; then\n\
                   cp '{}' '{}'\n\
                   echo 'gh: Bad credentials (HTTP 401)' >&2\n\
                   exit 1\n\
                 fi\n\
                 {swap_c_cmd}\
                 echo '{second_diagnostic}' >&2\n\
                 exit 1\n",
                calls.display(),
                record_b.display(),
                cache_path.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();

        let app_env = orbit_common::EnvSnapshot::from_vars([
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", scratch.path().display()),
            ),
            ("HOME".to_string(), scratch.path().display().to_string()),
        ])
        .with_github(Some(app), Some("test"));

        let error = orbit_engine::test_support::with_prerequisite_clock(
            || 1_000,
            |_, _| {},
            || {
                orbit_engine::run_private_vcs_operation(
                    &app_env,
                    "pr.status",
                    &json!({
                        "workspace_path": scratch.path(),
                        "pr": "42",
                        "identity_only": true,
                        "deadline_ms": 30_000_u64,
                    }),
                )
            },
        )
        .expect_err(label);
        assert!(
            error.to_string().contains(second_diagnostic),
            "{label}: expected `{second_diagnostic}`, got {error}"
        );
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "token-a\ntoken-b\n",
            "{label}: must stop after two spawns"
        );
        let cached = fs::read_to_string(&cache_path).unwrap();
        match expected_cached {
            None => assert_eq!(cached, "{}", "{label}"),
            Some(token) => assert!(
                cached.contains(token),
                "{label}: expected `{token}` to survive, got {cached}"
            ),
        }
    }
}
