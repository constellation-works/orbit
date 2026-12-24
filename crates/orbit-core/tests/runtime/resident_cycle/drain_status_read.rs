//! A live `resident_cycle_pipeline` run reads drain status (`orbit.workflow.auto`
//! action `status`) for its covered workspaces with or without any granted
//! right; an uncovered workspace is refused as `resident_scope_refused`; drain
//! controls and callers outside a live resident cycle keep the operator
//! requirement (ORB-26832).

use orbit_common::OrbitError;
use orbit_core::app::resident;
use orbit_core::runtime::workspace::catalog::{
    FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
};
use orbit_types::task::TaskArtifact;
use std::sync::Arc;

use super::*;

pub(super) struct HostWorkspaces {
    /// The catalog itself, so `open` can bind a peer without storing a bound
    /// runtime: a bound runtime kept here would own the `Arc` that owns it.
    me: std::sync::Weak<HostWorkspaces>,
    targets: Vec<FederatedWorkspaceTarget>,
    /// Unbound runtimes, in `targets` order.
    runtimes: Vec<Run>,
}

impl HostWorkspaces {
    pub(super) fn new(targets: Vec<FederatedWorkspaceTarget>, runtimes: Vec<Run>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            targets,
            runtimes,
        })
    }
}

impl WorkspaceCatalog for HostWorkspaces {
    fn resolve_scope(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        Ok(match scope {
            WorkspaceScope::Selectors(selectors) => self
                .targets
                .iter()
                .filter(|target| {
                    selectors.iter().any(|selector| {
                        selector == &target.workspace_id
                            || selector == &target.name
                            || selector == target.repo_root.to_string_lossy().as_ref()
                    })
                })
                .cloned()
                .collect(),
            _ => self.targets.clone(),
        })
    }

    fn open(&self, target: &FederatedWorkspaceTarget) -> Result<orbit_runtime::Stored, OrbitError> {
        let index = self
            .targets
            .iter()
            .position(|known| known.workspace_id == target.workspace_id)
            .expect("the catalog opens only workspaces it resolved");
        let catalog = self
            .me
            .upgrade()
            .expect("a catalog stays alive while a runtime opens through it");
        Ok(
            orbit_core::runtime::with_workspace_catalog(self.runtimes[index].clone(), catalog)
                .stored()
                .clone(),
        )
    }
}

/// Attach a second registered workspace sharing the host's `global` store.
pub(super) fn add_host_workspace(fx: &mut Fixture) -> (String, Run, TempDir) {
    let (mut peers, root) = add_host_workspaces(fx, &["other"]);
    let other = peers.pop().unwrap();
    (other.base().workspace_id().unwrap(), other, root)
}

/// Attach registered peers on the same owner host.
pub(super) fn add_host_workspaces(fx: &mut Fixture, names: &[&str]) -> (Vec<Run>, TempDir) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let home_raw = fx.runtime.clone();
    let mut targets = vec![FederatedWorkspaceTarget {
        workspace_id: fx.runtime.base().workspace_id().unwrap(),
        name: fx.runtime.base().workspace_label(),
        repo_root: fx.repo.clone(),
    }];
    let mut peers = Vec::new();
    for name in names {
        let repo = root.path().join(name);
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::write(repo.join(".orbit/config.toml"), CONFIG).unwrap();
        let runtime =
            orbit_core::composition::from_roots(&fx.global, &repo.join(".orbit")).unwrap();
        let workspace_id = runtime.base().workspace_id().unwrap();
        assert!(
            targets
                .iter()
                .all(|target| target.workspace_id != workspace_id)
        );
        targets.push(FederatedWorkspaceTarget {
            workspace_id,
            name: name.to_string(),
            repo_root: repo,
        });
        peers.push(runtime);
    }
    let catalog = HostWorkspaces::new(
        targets,
        std::iter::once(home_raw.clone())
            .chain(peers.iter().cloned())
            .collect(),
    );
    fx.runtime = orbit_core::runtime::with_workspace_catalog(home_raw, catalog.clone());
    for runtime in &mut peers {
        *runtime = orbit_core::runtime::with_workspace_catalog(runtime.clone(), catalog.clone());
    }
    (peers, root)
}

fn drain_status(
    runtime: &Run,
    workspace: &str,
    capability: McpCapability,
) -> Result<Value, String> {
    call(
        runtime,
        "orbit.workflow",
        json!({"action": "auto", "mode": "status", "workspace": workspace}),
        capability,
    )
}

fn assert_status_payload(reply: &Value, workspace: &str, expected_controls_authorized: bool) {
    assert_eq!(reply["schema_version"], 1, "{reply}");
    assert_eq!(reply["scope"], "drain", "{reply}");
    assert_eq!(reply["workspace"], workspace, "{reply}");
    assert_eq!(
        reply["controls_authorized"], expected_controls_authorized,
        "{reply}"
    );
    assert!(reply["capacity"].is_object(), "{reply}");
    assert!(reply["tasks"].is_array(), "{reply}");
}

#[test]
fn a_resident_cycle_reads_drain_status_for_covered_workspaces_without_any_right() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::a_resident_cycle_reads_drain_status_for_covered_workspaces_without_any_right",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, other_runtime, _keep_other) = add_host_workspace(&mut fx);
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");

    // Mandate with NO rights granted at all (never called `orbit resident grant`).
    let no_grant_mandate = fx.mandate(&watched);
    let run_no_grant = fx.cycle_run(&no_grant_mandate, "resident-drain-status-no-grant");
    let brief = fx.begin_cycle(&run_no_grant, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    fx.as_cycle_agent(&run_no_grant, || {
        let reply = drain_status(&fx.runtime, &home_id, McpCapability::Agent)
            .expect("a cycle with no granted rights still reads its own workspace drain status");
        assert_status_payload(&reply, &home_id, false);
    });
    resident::finish_resident_cycle(&fx.runtime, &run_no_grant).unwrap();

    // Mandate covering both `home` and `other`, with `workspaces` granted and
    // zero rights (`add: []`).
    let multi_mandate = fx.add_task(TaskAddParams {
        title: "[orchestration]: multi-ws - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let mandate_body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Coordinate across covered workspaces",
        "exit_criteria": ["All covered work completes"],
        "workspaces": [home_id, other_id],
        "watch": {"tasks": [watched], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    fx.update_task(
        &multi_mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                mandate_body.to_string(),
            )],
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.resident.grant",
        json!({"task_id": multi_mandate, "workspaces": [home_id, other_id]}),
    );
    let run_multi = fx.cycle_run(&multi_mandate, "resident-drain-status-multi-ws");
    let brief = fx.begin_cycle(&run_multi, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    fx.as_cycle_agent(&run_multi, || {
        let home_reply = drain_status(&fx.runtime, &home_id, McpCapability::Agent)
            .expect("reads home workspace drain status without rights");
        assert_status_payload(&home_reply, &home_id, false);

        // Routed to the second covered workspace's runtime, as CLI/MCP does.
        let other_reply = drain_status(&other_runtime, &other_id, McpCapability::Agent)
            .expect("reads covered workspace drain status without rights");
        assert_status_payload(&other_reply, &other_id, false);
    });
    resident::finish_resident_cycle(&fx.runtime, &run_multi).unwrap();

    // Also succeeds when the cycle holds a right (e.g. `dispatch`).
    let dispatch_mandate = fx.mandate(&watched);
    fx.grant(&dispatch_mandate, &["dispatch"]);
    let run_with_right = fx.cycle_run(&dispatch_mandate, "resident-drain-status-with-right");
    let brief = fx.begin_cycle(&run_with_right, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    fx.as_cycle_agent(&run_with_right, || {
        let reply = drain_status(&fx.runtime, &home_id, McpCapability::Agent)
            .expect("reads drain status with dispatch right too");
        assert_status_payload(&reply, &home_id, false);
    });
}

#[test]
fn drain_status_for_uncovered_workspace_is_refused_as_resident_scope_refused() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::drain_status_for_uncovered_workspace_is_refused_as_resident_scope_refused",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, other_runtime, _keep_other) = add_host_workspace(&mut fx);
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-drain-status-scope");
    fx.begin_cycle(&run, Utc::now());

    fx.as_cycle_agent(&run, || {
        let unknown_err = drain_status(&fx.runtime, "ws_not_granted", McpCapability::Agent)
            .expect_err("unknown workspace outside mandate");
        assert!(
            unknown_err.contains("resident_scope_refused"),
            "{unknown_err}"
        );

        let other_direct_err = drain_status(&fx.runtime, &other_id, McpCapability::Agent)
            .expect_err("uncovered registered workspace from home runtime");
        assert!(
            other_direct_err.contains("resident_scope_refused"),
            "{other_direct_err}"
        );

        let other_routed_err = drain_status(&other_runtime, &other_id, McpCapability::Agent)
            .expect_err("uncovered registered workspace routed to its runtime");
        assert!(
            other_routed_err.contains("resident_scope_refused"),
            "{other_routed_err}"
        );
    });
}

#[test]
fn drain_controls_from_a_cycle_and_status_outside_a_cycle_keep_operator_requirement() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::drain_controls_from_a_cycle_and_status_outside_a_cycle_keep_operator_requirement",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-drain-controls-refused");
    fx.begin_cycle(&run, Utc::now());

    // 1. Drain control actions from a live cycle holding `dispatch` stay refused.
    fx.as_cycle_agent(&run, || {
        for (label, input) in [
            (
                "start",
                json!({"action": "auto", "mode": "start", "for_seconds": 60, "workspace": workspace}),
            ),
            (
                "stop",
                json!({"action": "auto", "mode": "stop", "workspace": workspace}),
            ),
            (
                "resize",
                json!({"action": "auto", "mode": "resize", "concurrency": 2, "workspace": workspace}),
            ),
        ] {
            let error = call(&fx.runtime, "orbit.workflow", input, McpCapability::Agent)
                .expect_err("drain control stays operator-only");
            assert!(
                error.contains("capability denied:") && error.contains("operator"),
                "{label}: {error}"
            );
        }
    });
    assert!(
        orbit_core::app::run::workspace_drain_intent(fx.runtime.stored())
            .unwrap()
            .is_none(),
        "refused drain controls must write no drain intent"
    );

    // 2. Outside a live resident cycle, non-operator callers stay refused.
    // (a) Ordinary agent session with no run binding.
    let ordinary_err = drain_status(&fx.runtime, &workspace, McpCapability::Agent)
        .expect_err("ordinary agent without operator capability is refused");
    assert!(
        ordinary_err.contains("capability denied:") && ordinary_err.contains("operator"),
        "{ordinary_err}"
    );

    // (b) Another managed run (`agent_explore_pipeline`).
    let KeyedJobRunAdmission::Admitted(other) = fx
        .jobs
        .insert_automation_job_run("agent_explore_pipeline", json!({}), "not-a-cycle-drain")
        .unwrap()
    else {
        panic!("a fresh run key admits its run");
    };
    fx.as_cycle_agent(&other.run_id, || {
        let error = drain_status(&fx.runtime, &workspace, McpCapability::Agent)
            .expect_err("non-resident managed run is refused");
        assert!(
            error.contains("capability denied:") && error.contains("operator"),
            "{error}"
        );
    });

    // (c) A finished (no longer live) resident cycle run.
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    fx.as_cycle_agent(&run, || {
        let error = drain_status(&fx.runtime, &workspace, McpCapability::Agent)
            .expect_err("finished resident cycle is refused");
        assert!(
            error.contains("capability denied:") && error.contains("operator"),
            "{error}"
        );
    });

    // (d) A cycle run that never started (`observe` never granted a live cycle).
    let unstarted = fx.cycle_run(&mandate, "resident-drain-unstarted");
    fx.as_cycle_agent(&unstarted, || {
        let error = drain_status(&fx.runtime, &workspace, McpCapability::Agent)
            .expect_err("unstarted cycle run is refused");
        assert!(
            error.contains("capability denied:") && error.contains("operator"),
            "{error}"
        );
    });

    // 3. An operator caller outside a cycle still reads status with `controls_authorized: true`.
    let operator_reply = drain_status(&fx.runtime, &workspace, McpCapability::Operator)
        .expect("operator caller still reads drain status");
    assert_status_payload(&operator_reply, &workspace, true);
}

struct RegisteredWorkspace {
    id: String,
    name: String,
    repo_root: PathBuf,
    runtime: Run,
    _keep: TempDir,
}

/// Attach three sibling workspaces sharing the home checkout's directory
/// basename (`repo`), with distinct registered names — including one whose
/// registered name coincides with that checkout label.
fn add_colliding_basename_workspaces(
    fx: &mut Fixture,
) -> (
    RegisteredWorkspace,
    RegisteredWorkspace,
    RegisteredWorkspace,
) {
    let label = fx.runtime.base().workspace_label();
    let create = |registered_name: &str| {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let repo_root = root.path().join(&label);
        std::fs::create_dir_all(repo_root.join(".orbit")).unwrap();
        std::fs::write(repo_root.join(".orbit/config.toml"), CONFIG).unwrap();
        let runtime =
            orbit_core::composition::from_roots(&fx.global, &repo_root.join(".orbit")).unwrap();
        assert_eq!(runtime.base().workspace_label(), label);
        let id = runtime.base().workspace_id().unwrap();
        (id, registered_name.to_string(), repo_root, runtime, root)
    };

    let home_id = fx.runtime.base().workspace_id().unwrap();
    let (covered_id, covered_name, covered_root, covered_raw, covered_keep) =
        create("covered-registered");
    let (label_id, label_name, label_root, label_raw, label_keep) = create(&label);
    let (other_id, other_name, other_root, other_raw, other_keep) = create("uncovered-registered");

    let unique_ids: std::collections::BTreeSet<_> = [&home_id, &covered_id, &label_id, &other_id]
        .into_iter()
        .collect();
    assert_eq!(unique_ids.len(), 4, "all workspaces have distinct IDs");

    let catalog = HostWorkspaces::new(
        vec![
            FederatedWorkspaceTarget {
                workspace_id: home_id,
                name: "home-registered".into(),
                repo_root: fx.repo.clone(),
            },
            FederatedWorkspaceTarget {
                workspace_id: covered_id.clone(),
                name: covered_name.clone(),
                repo_root: covered_root.clone(),
            },
            FederatedWorkspaceTarget {
                workspace_id: label_id.clone(),
                name: label_name.clone(),
                repo_root: label_root.clone(),
            },
            FederatedWorkspaceTarget {
                workspace_id: other_id.clone(),
                name: other_name.clone(),
                repo_root: other_root.clone(),
            },
        ],
        vec![
            fx.runtime.clone(),
            covered_raw.clone(),
            label_raw.clone(),
            other_raw.clone(),
        ],
    );
    let home = orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog.clone());
    let covered_runtime = orbit_core::runtime::with_workspace_catalog(covered_raw, catalog.clone());
    let label_runtime = orbit_core::runtime::with_workspace_catalog(label_raw, catalog.clone());
    let other_runtime = orbit_core::runtime::with_workspace_catalog(other_raw, catalog.clone());
    fx.runtime = home;
    (
        RegisteredWorkspace {
            id: covered_id,
            name: covered_name,
            repo_root: covered_root,
            runtime: covered_runtime,
            _keep: covered_keep,
        },
        RegisteredWorkspace {
            id: label_id,
            name: label_name,
            repo_root: label_root,
            runtime: label_runtime,
            _keep: label_keep,
        },
        RegisteredWorkspace {
            id: other_id,
            name: other_name,
            repo_root: other_root,
            runtime: other_runtime,
            _keep: other_keep,
        },
    )
}

#[test]
fn colliding_checkout_basenames_and_labels_cannot_authorize_uncovered_drain_status() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::colliding_checkout_basenames_and_labels_cannot_authorize_uncovered_drain_status",
    ) {
        return;
    }
    let mut fx = fixture();
    let (covered_other, uncovered_label_collision, uncovered_distinct_name) =
        add_colliding_basename_workspaces(&mut fx);
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let home_path = fx.repo.to_string_lossy().into_owned();
    let covered_path = covered_other.repo_root.to_string_lossy().into_owned();
    let label_collision_path = uncovered_label_collision
        .repo_root
        .to_string_lossy()
        .into_owned();
    let distinct_uncovered_path = uncovered_distinct_name
        .repo_root
        .to_string_lossy()
        .into_owned();
    let watched = fx.task("Watched");

    // Grant covers home and `covered_other` (granted by registered name to verify
    // canonical catalog resolution) while leaving both colliding-basename siblings uncovered.
    let mandate = fx.add_task(TaskAddParams {
        title: "[orchestration]: colliding basenames - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let mandate_body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Read drain status only in covered workspaces",
        "exit_criteria": ["Covered work completes"],
        "workspaces": [home_id, covered_other.name],
        "watch": {"tasks": [watched], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    fx.update_task(
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                mandate_body.to_string(),
            )],
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.resident.grant",
        json!({"task_id": mandate, "workspaces": [home_id, covered_other.name]}),
    );
    let run = fx.cycle_run(&mandate, "resident-drain-status-colliding-labels");
    fx.begin_cycle(&run, Utc::now());

    fx.as_cycle_agent(&run, || {
        // Covered workspaces succeed via canonical ID, registered name, and
        // MCP-style checkout path replacement.
        for selector in [&home_id, "home-registered", &home_path] {
            let reply = drain_status(&fx.runtime, selector, McpCapability::Agent)
                .unwrap_or_else(|err| panic!("covered home `{selector}` should succeed: {err}"));
            assert_status_payload(&reply, selector, false);
        }
        for selector in [&covered_other.id, &covered_other.name, &covered_path] {
            let reply = drain_status(&covered_other.runtime, selector, McpCapability::Agent)
                .unwrap_or_else(|err| panic!("covered sibling `{selector}` should succeed: {err}"));
            assert_status_payload(&reply, selector, false);
        }

        // Uncovered workspace whose registered name coincides with the covered
        // checkout label (`repo`) is refused whether routed to its runtime (including
        // with MCP's checkout-path selector) or named from the covered home runtime.
        for (target_runtime, label, selector) in [
            (
                &uncovered_label_collision.runtime,
                "routed label-collision checkout path",
                label_collision_path.as_str(),
            ),
            (
                &uncovered_label_collision.runtime,
                "routed label-collision registered name",
                uncovered_label_collision.name.as_str(),
            ),
            (
                &uncovered_label_collision.runtime,
                "routed label-collision canonical id",
                uncovered_label_collision.id.as_str(),
            ),
            (
                &fx.runtime,
                "home runtime naming label-collision registered name",
                uncovered_label_collision.name.as_str(),
            ),
            (
                &fx.runtime,
                "home runtime naming label-collision checkout path",
                label_collision_path.as_str(),
            ),
        ] {
            let error = drain_status(target_runtime, selector, McpCapability::Agent)
                .expect_err(&format!("{label} must be refused"));
            assert!(error.contains("resident_scope_refused"), "{label}: {error}");
        }

        // Uncovered workspace sharing the directory basename with a distinct
        // registered name is also refused across all selectors and runtimes.
        for (target_runtime, label, selector) in [
            (
                &uncovered_distinct_name.runtime,
                "routed distinct-name checkout path",
                distinct_uncovered_path.as_str(),
            ),
            (
                &uncovered_distinct_name.runtime,
                "routed distinct-name registered name",
                uncovered_distinct_name.name.as_str(),
            ),
            (
                &uncovered_distinct_name.runtime,
                "routed distinct-name canonical id",
                uncovered_distinct_name.id.as_str(),
            ),
            (
                &fx.runtime,
                "home runtime naming distinct-name checkout path",
                distinct_uncovered_path.as_str(),
            ),
            (
                &fx.runtime,
                "home runtime naming distinct-name registered name",
                uncovered_distinct_name.name.as_str(),
            ),
            (
                &uncovered_distinct_name.runtime,
                "routed uncovered runtime even with covered home selector",
                home_id.as_str(),
            ),
        ] {
            let error = drain_status(target_runtime, selector, McpCapability::Agent)
                .expect_err(&format!("{label} must be refused"));
            assert!(error.contains("resident_scope_refused"), "{label}: {error}");
        }
    });
}

/// The resident prompt names the drain read residents may use. Pinned for
/// ORB-30002: residents called the operator-only observation route and logged
/// `auto-drain-observe-denied` every cycle, blind to why a drain sat idle.
#[test]
fn resident_cycle_prompt_names_the_drain_status_read_not_an_operator_route() {
    let activity = include_str!("../../../assets/activities/resident_cycle.yaml");
    assert!(
        activity.contains("drain admission, holds and capacity"),
        "resident_cycle.yaml must say which drain facts the status read gives (ORB-30002)"
    );
    assert!(
        activity.contains("`orbit.workflow` with `action` `auto` and `mode` `status`"),
        "resident_cycle.yaml must name the drain status read as the resident's drain read (ORB-30002)"
    );
    assert!(
        activity.contains("`orbit.workflow.run.observe`") && activity.contains("`orbit.run`"),
        "resident_cycle.yaml must name the operator-only observation routes residents must not use (ORB-30002)"
    );
}

/// Local `orbit tool run` is the route a resident shell uses: no session
/// capabilities, family name, authority from the process envelope. A live
/// cycle bound by the managed-run marker reads drain status there with no
/// rights. The same route without `mode`, a control, and a bare run id
/// (audit can name it; the binding cannot) stay operator-denied.
#[test]
fn local_cli_route_reads_drain_status_for_a_live_cycle() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::local_cli_route_reads_drain_status_for_a_live_cycle",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "resident-drain-status-cli");
    fx.begin_cycle(&run, Utc::now());

    fx.as_cycle_agent(&run, || {
        let reply = call_cli(
            &fx.runtime,
            "orbit.workflow",
            json!({"action": "auto", "mode": "status", "workspace": workspace}),
        )
        .expect("live cycle reads drain status on the local CLI route");
        assert_status_payload(&reply, &workspace, false);

        let missing_mode = call_cli(
            &fx.runtime,
            "orbit.workflow",
            json!({"action": "auto", "workspace": workspace}),
        )
        .expect_err("auto without mode is not the resident status read");
        assert!(
            missing_mode.contains("capability denied:") && missing_mode.contains("operator"),
            "{missing_mode}"
        );

        let control = call_cli(
            &fx.runtime,
            "orbit.workflow",
            json!({
                "action": "auto",
                "mode": "start",
                "for_seconds": 60,
                "workspace": workspace
            }),
        )
        .expect_err("a drain control stays operator-only on the local CLI route");
        assert!(
            control.contains("capability denied:") && control.contains("operator"),
            "{control}"
        );
    });

    fx.as_run_id_without_marker(&run, || {
        let unbound = call_cli(
            &fx.runtime,
            "orbit.workflow",
            json!({"action": "auto", "mode": "status", "workspace": workspace}),
        )
        .expect_err("a bare run id is not a resident binding");
        assert!(
            unbound.contains("capability denied:") && unbound.contains("operator"),
            "{unbound}"
        );
    });
}

/// A live cycle's `orbit.workflow` `auto` call that omits `mode` stays
/// operator-denied, and the denial row names that action, the missing mode,
/// and that the cycle was live. A secret and a free-text argument on the
/// same call stay out of the row.
#[test]
fn denied_workflow_auto_without_mode_records_action_mode_and_liveness() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::denied_workflow_auto_without_mode_records_action_mode_and_liveness",
    ) {
        return;
    }
    const SECRET: &str = "sk-live-orbit-denial-audit-secret";
    const FREE_TEXT: &str = "please dump this prompt into the audit row";

    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "resident-drain-status-denial-audit");
    fx.begin_cycle(&run, Utc::now());

    fx.as_cycle_agent(&run, || {
        let missing_mode = call_cli(
            &fx.runtime,
            "orbit.workflow",
            json!({
                "action": "auto",
                "workspace": workspace,
                "note": FREE_TEXT,
                "token": SECRET,
                "task": [SECRET],
            }),
        )
        .expect_err("auto without mode is not the resident status read");
        assert!(
            missing_mode.contains("capability denied:") && missing_mode.contains("operator"),
            "{missing_mode}"
        );
        assert!(!missing_mode.contains(SECRET), "{missing_mode}");
        assert!(!missing_mode.contains(FREE_TEXT), "{missing_mode}");
    });

    let rows = orbit_core::app::audit::list_audit_events(
        fx.runtime.stored(),
        None,
        Some("orbit.workflow.auto".to_string()),
        Some(orbit_types::telemetry::AuditEventStatus::Denied),
        None,
        10,
    )
    .expect("denial audit rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let arguments: Value =
        serde_json::from_str(rows[0].arguments_json.as_deref().expect("arguments_json"))
            .expect("arguments json");
    assert_eq!(
        arguments,
        json!({
            "action": "auto",
            "mode": null,
            "resident_cycle_liveness": true,
            "denial_correlation_version": 1,
            "authorization_refusal": true,
        }),
        "{arguments}"
    );
    let raw = rows[0].arguments_json.as_deref().unwrap();
    assert!(!raw.contains(SECRET), "{raw}");
    assert!(!raw.contains(FREE_TEXT), "{raw}");
    assert!(!raw.contains(&workspace), "{raw}");
    let error = rows[0].error_message.as_deref().unwrap_or("");
    assert!(!error.contains(SECRET), "{error}");
    assert!(!error.contains(FREE_TEXT), "{error}");
}

/// A denial's liveness is read from the env the call was dispatched with, not
/// the runtime's own. Only the explicit env names the live cycle, and the
/// refusal (a retired plugin callback credential in that env) is raised
/// before the registered tool runs, so the row's liveness is the dispatch's own
/// answer (ORB-31669).
#[test]
fn denial_liveness_is_read_from_the_dispatching_env_not_the_runtime_env() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::denial_liveness_is_read_from_the_dispatching_env_not_the_runtime_env",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "resident-denial-liveness-dispatching-env");
    fx.begin_cycle(&run, Utc::now());

    // The runtime was composed without the managed-run marker. Only this env
    // names the live cycle, and the retired token makes the callback refusal.
    let dispatching = orbit_common::EnvSnapshot::from_vars([
        ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
        ("ORBIT_RUN_ID", run.as_str()),
        ("ORBIT_PLUGIN_CALLBACK", "retired-token"),
    ]);
    let (tool, input) = orbit_types::tool::tool_family_call(
        "orbit.workflow",
        json!({"action": "auto", "workspace": workspace}),
    );
    let error =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
            &fx.runtime,
            &dispatching,
            orbit_core::adapter::command::ToolCommandCall {
                name: &tool,
                input,
                agent_override: None,
                model_override: None,
                entry_point: ToolEntryPoint::Cli,
                session_context: ToolSessionContext {
                    transport: Some(McpTransport::Local),
                    ..Default::default()
                },
            },
        )
        .expect_err("a retired callback credential is refused");
    assert!(
        error.to_string().contains("retired callback credential"),
        "{error}"
    );

    let rows = orbit_core::app::audit::list_audit_events(
        fx.runtime.stored(),
        None,
        Some("orbit.workflow.auto".to_string()),
        Some(orbit_types::telemetry::AuditEventStatus::Denied),
        None,
        10,
    )
    .expect("denial audit rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let arguments: Value =
        serde_json::from_str(rows[0].arguments_json.as_deref().expect("arguments_json"))
            .expect("arguments json");
    assert_eq!(
        arguments["resident_cycle_liveness"],
        json!(true),
        "liveness must come from the dispatching env: {arguments}"
    );
}

#[test]
fn denied_workflow_auto_mode_does_not_disclose_secrets_in_audit_or_export() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::drain_status_read::denied_workflow_auto_mode_does_not_disclose_secrets_in_audit_or_export",
    ) {
        return;
    }
    const SECRET: &str = "sk-live-example-secret";
    const FREE_TEXT: &str = "private-free-text";
    let fx = fixture();
    for mode in [SECRET, FREE_TEXT, "status"] {
        let error = call_cli(
            &fx.runtime,
            "orbit.workflow",
            json!({"action": "auto", "mode": mode}),
        )
        .expect_err("ordinary caller is denied");
        assert!(error.contains("capability denied:"), "{error}");
    }
    let rows = orbit_core::app::audit::list_audit_events(
        fx.runtime.stored(),
        None,
        Some("orbit.workflow.auto".to_string()),
        Some(orbit_types::telemetry::AuditEventStatus::Denied),
        None,
        10,
    )
    .expect("persisted audit rows");
    assert_eq!(rows.len(), 3);
    let modes: Vec<Value> = rows
        .iter()
        .map(|row| {
            serde_json::from_str::<Value>(row.arguments_json.as_deref().unwrap()).unwrap()["mode"]
                .clone()
        })
        .collect();
    assert_eq!(
        modes
            .iter()
            .filter(|mode| **mode == json!("status"))
            .count(),
        1
    );
    assert_eq!(modes.iter().filter(|mode| mode.is_null()).count(), 2);
    let core = orbit_core::composition::core_for_command(fx.runtime.clone());
    let orbit_core::app::audit::Outcome::Exported(exported) = orbit_core::app::audit::exec(
        &core,
        orbit_core::app::audit::Command::Export {
            since: None,
            tool: Some("orbit.workflow.auto".to_string()),
        },
    )
    .expect("audit export") else {
        panic!("expected export");
    };
    assert_eq!(exported.len(), 3);
    for data in [
        serde_json::to_string(&rows).unwrap(),
        serde_json::to_string(&exported).unwrap(),
    ] {
        assert!(!data.contains(SECRET), "secret in audit data: {data}");
        assert!(!data.contains(FREE_TEXT), "free text in audit data: {data}");
    }
}
