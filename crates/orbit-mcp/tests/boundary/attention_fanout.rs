//! The attention fan-out on the federated mux: authority per host, unreadable
//! destinations as items, the outer deadline, and one cursor across hosts.

use orbit_common::OrbitError;
use orbit_mcp::McpHost;
use orbit_mcp::federated::{
    AttentionFanout, Destination, DestinationProbe, DestinationSnapshot, FederatedMcpHost,
    RoutedSession,
};
use orbit_types::tool::{ToolSessionContext, mcp_advertised_tool_name};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use crate::scripted_destination::{OWNER_MACHINE, workspace};

const FOLLOWER_MACHINE: &str = "hm_follower";

/// Workspaces one candidate read carries, as the hop batches them.
const WORKSPACES_PER_READ: usize = 16;

type AttentionCallHandler = Arc<dyn Fn(&Value) -> Result<Value, OrbitError> + Send + Sync>;

#[derive(Clone)]
enum Behaviour {
    Answer(Value),
    SelectorRefusal {
        remote: bool,
    },
    Down,
    AnswersAs(&'static str),
    WithoutAttention,
    Slow(Duration),
    /// Lists [`stalling_workspaces`] and answers its first batch's read with
    /// the body, then holds every later read for the delay.
    StallsAfterFirst(Value, Duration),
    /// Lists `workspaces` (or the default snapshot workspace when `None`) and
    /// invokes `handler` on each batch read (1-based batch index), allowing
    /// deterministic deadline shifts.
    ScriptedBatches {
        workspaces: Option<Vec<String>>,
        handler: Arc<dyn Fn(usize) -> Value + Send + Sync>,
    },
    /// Lists `workspaces` and invokes `handler` with the raw call arguments,
    /// allowing per-batch errors and partial responses.
    ScriptedCalls {
        workspaces: Vec<String>,
        handler: AttentionCallHandler,
    },
    /// The reading host's own open fails, and the failure's wording repeats the
    /// SSH-only refusal. A probe that serves the local destination must report
    /// it: only the probe's transport may leave the reader out [ORB-28043].
    LocalOpenRefused,
}

/// Destinations whose behaviour a test changes between polls.
#[derive(Clone, Default)]
struct Fleet {
    behaviours: Arc<Mutex<HashMap<String, Behaviour>>>,
    hops: Arc<Mutex<Vec<(String, Value)>>>,
    /// Machines whose routed session was dropped, in order: a hop is over.
    closed: Arc<Mutex<Vec<String>>>,
    /// An SSH-only probe: it has no route to the implicit local destination.
    ssh_only: bool,
}

impl Fleet {
    fn set(&self, machine_id: &str, behaviour: Behaviour) {
        self.behaviours
            .lock()
            .unwrap()
            .insert(machine_id.to_string(), behaviour);
    }
}

impl DestinationProbe for Fleet {
    fn probe(&self, destination: &Destination) -> Result<DestinationSnapshot, OrbitError> {
        Ok(snapshot(&destination.machine_id))
    }

    fn serves_local(&self) -> bool {
        !self.ssh_only
    }

    fn open_route(&self, destination: &Destination) -> Result<Box<dyn RoutedSession>, OrbitError> {
        let behaviour = self.behaviours.lock().unwrap()[&destination.machine_id].clone();
        match behaviour {
            Behaviour::LocalOpenRefused => Err(OrbitError::UnreachableDestination(format!(
                "{}: local destination cannot be opened over SSH",
                destination.machine_id
            ))),
            Behaviour::Down => Err(OrbitError::UnreachableDestination(format!(
                "{}: ssh: connect to host owner port 22: Connection refused\nsecond line",
                destination.machine_id
            ))),
            Behaviour::Slow(delay) => {
                std::thread::sleep(delay);
                Err(OrbitError::UnreachableDestination("late".into()))
            }
            behaviour => Ok(Box::new(Route {
                machine_id: destination.machine_id.clone(),
                behaviour,
                hops: Arc::clone(&self.hops),
                closed: Arc::clone(&self.closed),
                batch_index: 0,
            })),
        }
    }
}

struct Route {
    machine_id: String,
    behaviour: Behaviour,
    hops: Arc<Mutex<Vec<(String, Value)>>>,
    closed: Arc<Mutex<Vec<String>>>,
    batch_index: usize,
}

impl Drop for Route {
    fn drop(&mut self) {
        self.closed.lock().unwrap().push(self.machine_id.clone());
    }
}

impl RoutedSession for Route {
    fn snapshot(&mut self) -> Result<DestinationSnapshot, OrbitError> {
        let answering = match self.behaviour {
            Behaviour::AnswersAs(other) => other.to_string(),
            _ => self.machine_id.clone(),
        };
        let mut listed = snapshot(&answering);
        match &self.behaviour {
            Behaviour::StallsAfterFirst(..) => {
                listed.workspaces = stalling_workspaces()
                    .iter()
                    .map(|id| workspace(id, Some(OWNER_MACHINE)))
                    .collect();
            }
            Behaviour::ScriptedBatches {
                workspaces: Some(ids),
                ..
            }
            | Behaviour::ScriptedCalls {
                workspaces: ids, ..
            } => {
                listed.workspaces = ids
                    .iter()
                    .map(|id| workspace(id, Some(OWNER_MACHINE)))
                    .collect();
            }
            _ => {}
        }
        Ok(listed)
    }

    fn advertised_tools(&mut self) -> Result<Vec<String>, OrbitError> {
        let mut tools = vec!["orbit_workspace_list".to_string()];
        if !matches!(self.behaviour, Behaviour::WithoutAttention) {
            tools.push(mcp_advertised_tool_name("orbit.attention"));
        }
        Ok(tools)
    }

    fn supports_tool_argument(&mut self, name: &str, argument: &str) -> Result<bool, OrbitError> {
        let _ = (name, argument);
        Ok(false)
    }

    fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        assert_eq!(name, "orbit.attention");
        assert_eq!(
            session_context.mcp_client_name.as_deref(),
            Some("orbit-federated-mux"),
            "a hop must announce the aggregator so the destination honours candidate_read"
        );
        self.hops
            .lock()
            .unwrap()
            .push((self.machine_id.clone(), arguments.clone()));
        match &self.behaviour {
            Behaviour::Answer(body) => Ok(body.clone()),
            Behaviour::StallsAfterFirst(body, delay) => {
                if arguments["workspace"] == json!(stalling_workspaces()[..WORKSPACES_PER_READ]) {
                    return Ok(body.clone());
                }
                std::thread::sleep(*delay);
                Ok(candidate_read(vec![]))
            }
            Behaviour::ScriptedBatches { handler, .. } => {
                self.batch_index += 1;
                Ok(handler(self.batch_index))
            }
            Behaviour::ScriptedCalls { handler, .. } => handler(&arguments),
            Behaviour::SelectorRefusal { remote } => {
                let message = "tool 'orbit.attention' requires an explicit workspace selector";
                if *remote {
                    Err(OrbitError::RemoteTool {
                        code: "invalid_input".into(),
                        message: message.into(),
                        payload: json!({"code": "invalid_input", "message": message}),
                    })
                } else {
                    Err(OrbitError::InvalidInput(message.into()))
                }
            }
            _ => unreachable!("only answering destinations are called"),
        }
    }
}

#[derive(Clone)]
struct SkewProbe {
    snapshots: HashMap<String, DestinationSnapshot>,
}

impl DestinationProbe for SkewProbe {
    fn probe(&self, destination: &Destination) -> Result<DestinationSnapshot, OrbitError> {
        Ok(self.snapshots[&destination.machine_id].clone())
    }

    fn open_route(&self, destination: &Destination) -> Result<Box<dyn RoutedSession>, OrbitError> {
        Ok(Box::new(SkewRoute {
            snapshot: self.snapshots[&destination.machine_id].clone(),
        }))
    }
}

struct SkewRoute {
    snapshot: DestinationSnapshot,
}

impl RoutedSession for SkewRoute {
    fn snapshot(&mut self) -> Result<DestinationSnapshot, OrbitError> {
        Ok(self.snapshot.clone())
    }

    fn advertised_tools(&mut self) -> Result<Vec<String>, OrbitError> {
        Ok(vec![
            "orbit_workspace_list".to_string(),
            mcp_advertised_tool_name("orbit.attention"),
        ])
    }

    fn supports_tool_argument(&mut self, _name: &str, _argument: &str) -> Result<bool, OrbitError> {
        Ok(false)
    }

    fn call_tool(
        &mut self,
        name: &str,
        _arguments: Value,
        _session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        assert_eq!(name, "orbit.attention");
        let mut body = candidate_read(vec![]);
        body["filters"]["workspace"] = json!(
            self.snapshot
                .workspaces
                .iter()
                .map(|ws| json!({"id": ws.id, "name": ws.name}))
                .collect::<Vec<_>>()
        );
        Ok(body)
    }
}

/// The workspaces a [`Behaviour::StallsAfterFirst`] destination lists, in
/// the order it is read: two full batches, then a third of two.
fn stalling_workspaces() -> Vec<String> {
    std::iter::once("ws_orbit".to_string())
        .chain((1..2 * WORKSPACES_PER_READ + 2).map(|index| format!("ws_{index:02}")))
        .collect()
}

fn snapshot(machine_id: &str) -> DestinationSnapshot {
    DestinationSnapshot {
        machine_id: machine_id.to_string(),
        // Both hosts list the workspace the owner owns.
        workspaces: vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
        ..Default::default()
    }
}

fn item(kind: &str, machine_id: &str, task: &str, fingerprint: &str) -> Value {
    json!({
        "id": format!("att_{kind}_{task}"),
        "kind": kind,
        "severity": "medium",
        "workspace": {"id": "ws_orbit", "name": "orbit"},
        "host": {"machine_id": machine_id, "name": machine_id},
        "refs": {"task_id": task},
        "task": {"status": "proposed", "tags": [], "title": task},
        "since": "2026-11-01T00:00:00Z",
        "age_seconds": 3600,
        "reason": format!("{task} holds a warning"),
        "detail": {},
        "next": {"summary": "Re-pilot", "command": format!("orbit task show {task}")},
        "fingerprint": fingerprint,
    })
}

fn candidate_read(items: Vec<Value>) -> Value {
    json!({
        "schema_version": 1,
        "generated_at": "2026-11-02T00:00:00Z",
        "candidate_read": true,
        "filters": {"workspace": [{"id": "ws_orbit", "name": "orbit"}]},
        "counts": {"matching": items.len(), "returned": items.len(), "truncated": false,
                   "by_kind": {}, "by_severity": {}},
        "cursor": {"next": "atc1.discarded", "status": "none"},
        "items": items,
        "degraded": [],
        "message": "candidate items",
    })
}

fn mux(fleet: &Fleet, budget: Duration) -> FederatedMcpHost {
    FederatedMcpHost::new(
        vec![
            Destination::local(FOLLOWER_MACHINE, "mac"),
            Destination::ssh("owner.example", OWNER_MACHINE),
        ],
        Arc::new(fleet.clone()),
    )
    .with_attention_fanout(AttentionFanout {
        budget,
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
        host_registry_root: None,
    })
}

fn attention(mux: &FederatedMcpHost, input: Value) -> Value {
    mux.call_tool("orbit_attention", input, ToolSessionContext::default())
        .expect("the fan-out answers even when a host does not")
}

fn kinds(response: &Value) -> Vec<&str> {
    response["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect()
}

#[test]
fn older_destination_retries_unknown_candidate_field() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedCalls {
            workspaces: vec!["ws_orbit".into()],
            handler: Arc::new(|input| {
                if input.get("candidate_read").is_some() {
                    Err(OrbitError::InvalidInput(
                        "unknown field 'candidate_read'".into(),
                    ))
                } else {
                    Ok(json!({"items": [], "counts": {"returned": 0, "truncated": false}}))
                }
            }),
        },
    );
    let response = attention(&mux(&fleet, Duration::from_secs(20)), json!({"all": true}));
    let hops = fleet.hops.lock().unwrap();
    let calls: Vec<_> = hops
        .iter()
        .filter(|(host, _)| host == OWNER_MACHINE)
        .collect();
    assert_eq!(calls.len(), 2, "{response}");
    assert_eq!(calls[0].1["candidate_read"], true);
    assert!(calls[1].1.get("candidate_read").is_none());
}

/// A host that predates `awaits` sends items without it: they read as
/// `operator`, and the filter is applied here instead of being sent to it.
#[test]
fn an_item_from_an_older_host_waits_for_the_operator() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let older = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
    let mut newer = item("friction_untriaged", OWNER_MACHINE, "ORB-2", "fp_2");
    newer["awaits"] = json!("agent");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::Answer(candidate_read(vec![older, newer])),
    );
    let mux = mux(&fleet, Duration::from_secs(20));

    for (awaits, kind) in [
        ("operator", "pilot_warning"),
        ("agent", "friction_untriaged"),
    ] {
        let response = attention(&mux, json!({"all": true, "awaits": [awaits]}));
        assert_eq!(kinds(&response), [kind], "{response}");
        assert_eq!(response["items"][0]["awaits"], awaits, "{response}");
        let others = response["others"]["by_kind"].as_object().unwrap();
        assert_eq!(
            others.len(),
            1,
            "the other party's item is counted: {response}"
        );
    }
    let hops = fleet.hops.lock().unwrap();
    assert!(hops.iter().all(|(_, call)| call.get("awaits").is_none()));
}

/// A gap from a host that predates `awaits`, and a host that does not answer,
/// could hide an operator item.
#[test]
fn a_gap_that_does_not_say_could_hide_an_operator_item() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let gap = |kind: &str| {
        json!({"scope": "workspace:ws_orbit", "kind": kind,
               "code": "source_unavailable", "message": "unread"})
    };
    let mut newer = gap("run_failed");
    newer["awaits"] = json!("agent");
    let mut body = candidate_read(vec![]);
    body["degraded"] = json!([gap("claim_stale"), newer]);
    fleet.set(OWNER_MACHINE, Behaviour::Answer(body));
    let mux = mux(&fleet, Duration::from_secs(20));
    let parties = |response: &Value| {
        response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| format!("{} {}", entry["kind"], entry["awaits"]))
            .collect::<Vec<_>>()
    };

    let answered = attention(&mux, json!({"all": true}));
    let mut said = parties(&answered);
    said.sort();
    assert_eq!(
        said,
        [r#""claim_stale" "operator""#, r#""run_failed" "agent""#],
        "{answered}"
    );
    fleet.set(OWNER_MACHINE, Behaviour::Down);
    let silent = attention(&mux, json!({"all": true}));
    assert_eq!(
        parties(&silent),
        [r#""host_unhealthy" "operator""#],
        "{silent}"
    );
}

/// A host that goes unreachable and comes back must not re-inject what the
/// caller already saw: the cursor minted while `degraded` was non-empty
/// carries the seen hashes forward (attention-cursor rule 4).
#[test]
fn an_owner_that_drops_out_and_returns_does_not_reinject_seen_items() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let owner_items = candidate_read(vec![item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1")]);
    fleet.set(OWNER_MACHINE, Behaviour::Answer(owner_items.clone()));
    let mux = mux(&fleet, Duration::from_secs(20));

    let first = attention(&mux, json!({"all": true}));
    assert_eq!(kinds(&first), ["pilot_warning"], "{first}");
    assert_eq!(first["items"][0]["host"]["machine_id"], OWNER_MACHINE);
    assert_eq!(
        first["items"][0]["workspace"]["selector"],
        format!("{OWNER_MACHINE}/ws_orbit"),
        "items carry the selector their host lists: {first}"
    );
    assert_eq!(first["hosts"].as_array().unwrap().len(), 2, "{first}");
    // `all` is read one listed workspace at a time.
    for (_, hop) in fleet.hops.lock().unwrap().iter() {
        assert_eq!(hop["candidate_read"], true, "{hop}");
        assert_eq!(hop["workspace"], json!(["ws_orbit"]), "{hop}");
        assert!(hop.get("all").is_none(), "{hop}");
        assert!(
            hop.get("since").is_none() && hop.get("limit").is_none(),
            "{hop}"
        );
    }

    fleet.set(OWNER_MACHINE, Behaviour::Down);
    let blind = attention(&mux, json!({"all": true, "since": first["cursor"]["next"]}));
    assert_eq!(kinds(&blind), ["host_unhealthy"], "{blind}");
    let unhealthy = &blind["items"][0];
    assert_eq!(
        unhealthy["severity"], "critical",
        "the owner of an in-scope workspace: {blind}"
    );
    assert_eq!(unhealthy["detail"]["cause"], "unreachable_destination");
    assert_eq!(
        unhealthy["awaits"], "operator",
        "the work of the owner's workspace stands still: {blind}"
    );
    assert_eq!(unhealthy["host"]["name"], "dk-server-2");
    assert_eq!(unhealthy["workspace"], json!({"id": null, "name": null}));
    assert!(
        unhealthy["reason"]
            .as_str()
            .unwrap()
            .starts_with("dk-server-2 unreachable: "),
        "{unhealthy}"
    );
    assert_eq!(
        blind["degraded"][0]["code"], "unreachable_destination",
        "{blind}"
    );

    // Excluding the kind hides the item, never the blind spot.
    let excluded = attention(
        &mux,
        json!({"all": true, "exclude_kind": "host_unhealthy", "since": first["cursor"]["next"]}),
    );
    assert_eq!(excluded["items"], json!([]), "{excluded}");
    assert_eq!(excluded["degraded"][0]["code"], "unreachable_destination");
    let message = excluded["message"].as_str().unwrap();
    assert!(
        message.starts_with("No items found; 1 sources could not be read"),
        "an empty list with a blind host is not all-clear: {message}"
    );

    fleet.set(OWNER_MACHINE, Behaviour::Answer(owner_items));
    let recovered = attention(&mux, json!({"all": true, "since": blind["cursor"]["next"]}));
    assert_eq!(
        recovered["items"],
        json!([]),
        "the returning owner re-injected an item already shown: {recovered}"
    );
    assert_eq!(recovered["counts"]["unchanged"], 1, "{recovered}");
}

/// A pinned identity mismatch and a binary without the tool are
/// `host_unhealthy` with the federated routing identity, and a slow host is
/// cut at the outer deadline instead of holding the call.
#[test]
fn unreadable_destinations_become_items_within_the_budget() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));

    for (behaviour, cause) in [
        (
            Behaviour::AnswersAs("hm_impostor"),
            "unreachable_destination",
        ),
        (Behaviour::WithoutAttention, "tool_not_on_this_host"),
    ] {
        fleet.set(OWNER_MACHINE, behaviour);
        let response = attention(&mux(&fleet, Duration::from_secs(20)), json!({}));
        assert_eq!(kinds(&response), ["host_unhealthy"], "{response}");
        assert_eq!(response["items"][0]["detail"]["cause"], cause, "{response}");
        assert_eq!(response["degraded"][0]["code"], cause, "{response}");
    }

    // A host that owns nothing in scope leaves no work standing.
    fleet.set(OWNER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    fleet.set(FOLLOWER_MACHINE, Behaviour::Down);
    let from_owner = FederatedMcpHost::new(
        vec![
            Destination::local(OWNER_MACHINE, "dk-server-2"),
            Destination::ssh("follower.example", FOLLOWER_MACHINE),
        ],
        Arc::new(fleet.clone()),
    );
    let response = attention(&from_owner, json!({}));
    assert_eq!(kinds(&response), ["host_unhealthy"], "{response}");
    assert_eq!(response["items"][0]["awaits"], "agent", "{response}");
    assert_eq!(response["degraded"][0]["awaits"], "operator", "{response}");
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));

    fleet.set(OWNER_MACHINE, Behaviour::Slow(Duration::from_secs(5)));
    let started = Instant::now();
    let response = attention(&mux(&fleet, Duration::from_millis(300)), json!({}));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "one slow host held the call for {:?}",
        started.elapsed()
    );
    assert_eq!(kinds(&response), ["host_unhealthy"], "{response}");
    assert_eq!(
        response["items"][0]["detail"]["cause"],
        "unreachable_destination"
    );
}

/// A host still reading at the deadline keeps what it delivered: the read
/// returns the other hosts' items, the workspaces the slow host answered,
/// and that host's `host_unhealthy` naming the workspaces it did not reach.
#[test]
fn a_host_past_the_budget_keeps_the_workspaces_it_delivered() {
    let fleet = Fleet::default();
    let follower_item = item("pilot_hold", FOLLOWER_MACHINE, "ORB-2", "fp_2");
    fleet.set(
        FOLLOWER_MACHINE,
        Behaviour::Answer(candidate_read(vec![follower_item])),
    );
    let delivered = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::StallsAfterFirst(candidate_read(vec![delivered]), Duration::from_secs(5)),
    );

    let started = Instant::now();
    let response = attention(&mux(&fleet, Duration::from_millis(800)), json!({}));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the slow host held the call for {:?}",
        started.elapsed()
    );
    let mut got = kinds(&response);
    got.sort_unstable();
    assert_eq!(
        got,
        ["host_unhealthy", "pilot_hold", "pilot_warning"],
        "the other host's item, the slow host's delivered item and its health: {response}"
    );
    let from = |kind: &str| {
        response["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == kind)
            .unwrap()["host"]["machine_id"]
            .clone()
    };
    assert_eq!(from("pilot_hold"), FOLLOWER_MACHINE, "{response}");
    assert_eq!(from("pilot_warning"), OWNER_MACHINE, "{response}");
    let unhealthy = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "host_unhealthy")
        .unwrap();
    assert_eq!(unhealthy["host"]["machine_id"], OWNER_MACHINE);
    assert_eq!(unhealthy["detail"]["cause"], "unreachable_destination");
    assert_eq!(
        unhealthy["severity"], "critical",
        "the owner of an in-scope workspace: {response}"
    );
    let blind = response["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["code"] == "unreachable_destination")
        .unwrap_or_else(|| panic!("the slow host is a blind spot: {response}"));
    let message = blind["message"].as_str().unwrap();
    assert!(
        message.ends_with(&format!(
            "; read 16 of 34 workspaces, not {}",
            stalling_workspaces()[WORKSPACES_PER_READ..].join(", ")
        )),
        "the unread workspaces are named: {message}"
    );
}

/// The hop of a host that stalls after its first batch stops at the
/// deadline: once the stalled read returns to a caller that is gone, the
/// remaining batches are not read.
#[test]
fn a_hop_past_the_deadline_reads_no_further_workspaces() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let delivered = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::StallsAfterFirst(candidate_read(vec![delivered]), Duration::from_millis(1200)),
    );

    let started = Instant::now();
    attention(&mux(&fleet, Duration::from_millis(300)), json!({}));
    assert!(
        started.elapsed() < Duration::from_millis(1100),
        "the call outlived the stalled read: {:?}",
        started.elapsed()
    );

    // Wait for the owner's hop to end (its session drops), then see what it read.
    let waited = Instant::now();
    while !fleet
        .closed
        .lock()
        .unwrap()
        .iter()
        .any(|m| m == OWNER_MACHINE)
    {
        assert!(
            waited.elapsed() < Duration::from_secs(10),
            "the owner's hop never ended"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let read: Vec<Value> = fleet
        .hops
        .lock()
        .unwrap()
        .iter()
        .filter(|(machine, _)| machine == OWNER_MACHINE)
        .map(|(_, hop)| hop["workspace"].clone())
        .collect();
    assert_eq!(
        read,
        [
            json!(stalling_workspaces()[..WORKSPACES_PER_READ]),
            json!(stalling_workspaces()[WORKSPACES_PER_READ..2 * WORKSPACES_PER_READ])
        ],
        "a batch was read after the call returned"
    );
}

/// A hop whose `Read` report hits the deadline before `fan_out` drops its
/// receiver stops reading remaining batches and reports `host_unhealthy` and
/// `degraded` alongside the already-delivered items, never `reachable` with
/// silently skipped workspaces [ORB-35197].
#[test]
fn a_hop_hitting_the_deadline_on_read_with_unread_workspaces_reports_unhealthy() {
    let start = Instant::now();
    let now = Arc::new(Mutex::new(start));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().unwrap())
    };
    // Both hops pass `Planned` before either enters `call_tool`, so waiting on
    // this barrier ensures `FOLLOWER_MACHINE` is past `Planned` before the
    // clock advances past the deadline.
    let planned_barrier = Arc::new(Barrier::new(2));
    let fleet = Fleet::default();
    let follower_item = item("pilot_hold", FOLLOWER_MACHINE, "ORB-2", "fp_2");
    fleet.set(
        FOLLOWER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: None,
            handler: Arc::new({
                let barrier = Arc::clone(&planned_barrier);
                let follower_item = follower_item.clone();
                move |_| {
                    barrier.wait();
                    candidate_read(vec![follower_item.clone()])
                }
            }),
        },
    );
    let delivered = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: Some(stalling_workspaces()),
            handler: Arc::new({
                let barrier = Arc::clone(&planned_barrier);
                let now = Arc::clone(&now);
                let delivered = delivered.clone();
                move |batch| {
                    if batch == 1 {
                        barrier.wait();
                        *now.lock().unwrap() = start + Duration::from_secs(21);
                        return candidate_read(vec![delivered.clone()]);
                    }
                    panic!("unexpected batch {batch} read after Read report hit deadline");
                }
            }),
        },
    );

    let host = mux(&fleet, Duration::from_secs(20)).with_attention_fanout_clock_for_test(clock);
    let response = attention(&host, json!({}));

    let owner_hops: Vec<Value> = fleet
        .hops
        .lock()
        .unwrap()
        .iter()
        .filter(|(machine, _)| machine == OWNER_MACHINE)
        .map(|(_, hop)| hop["workspace"].clone())
        .collect();
    assert_eq!(
        owner_hops,
        [json!(stalling_workspaces()[..WORKSPACES_PER_READ])],
        "unread batches must not be read after the deadline: {owner_hops:?}"
    );

    let host_statuses: BTreeMap<&str, &str> = response["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["machine_id"].as_str().unwrap(),
                entry["reachability"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(host_statuses[FOLLOWER_MACHINE], "reachable", "{response}");
    assert_eq!(
        host_statuses[OWNER_MACHINE], "unreachable_destination",
        "{response}"
    );

    let mut got = kinds(&response);
    got.sort_unstable();
    assert_eq!(
        got,
        ["host_unhealthy", "pilot_hold", "pilot_warning"],
        "already-delivered items must accompany host_unhealthy: {response}"
    );
    let unhealthy = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "host_unhealthy")
        .unwrap();
    assert_eq!(unhealthy["host"]["machine_id"], OWNER_MACHINE);
    assert_eq!(unhealthy["detail"]["cause"], "unreachable_destination");
    assert_eq!(unhealthy["severity"], "critical", "{response}");

    let blind = response["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["code"] == "unreachable_destination")
        .unwrap_or_else(|| panic!("the stopped host must be in degraded: {response}"));
    let message = blind["message"].as_str().unwrap();
    assert!(
        message.ends_with(&format!(
            "; read 16 of 34 workspaces, not {}",
            stalling_workspaces()[WORKSPACES_PER_READ..].join(", ")
        )),
        "degraded must name the unread workspaces: {message}"
    );
}

/// When the deadline elapses on the final batch's `Read` report while
/// `fan_out` still drains `receiver`, every planned workspace was read so the
/// destination reports `reachable`.
#[test]
fn a_hop_hitting_the_deadline_on_its_final_batch_reports_reachable() {
    let start = Instant::now();
    let now = Arc::new(Mutex::new(start));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().unwrap())
    };
    let planned_barrier = Arc::new(Barrier::new(2));
    let fleet = Fleet::default();
    fleet.set(
        FOLLOWER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: None,
            handler: Arc::new({
                let barrier = Arc::clone(&planned_barrier);
                move |_| {
                    barrier.wait();
                    candidate_read(vec![])
                }
            }),
        },
    );
    let delivered = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: Some(stalling_workspaces()),
            handler: Arc::new({
                let barrier = Arc::clone(&planned_barrier);
                let now = Arc::clone(&now);
                let delivered = delivered.clone();
                move |batch| {
                    if batch == 1 {
                        barrier.wait();
                    }
                    if batch == 3 {
                        *now.lock().unwrap() = start + Duration::from_secs(21);
                        return candidate_read(vec![delivered.clone()]);
                    }
                    candidate_read(vec![])
                }
            }),
        },
    );

    let host = mux(&fleet, Duration::from_secs(20)).with_attention_fanout_clock_for_test(clock);
    let response = attention(&host, json!({}));

    assert_eq!(kinds(&response), ["pilot_warning"], "{response}");
    assert_eq!(response["degraded"], json!([]), "{response}");
    assert!(
        response["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["reachability"] == "reachable"),
        "{response}"
    );
}

/// One destination whose successful batches fill the per-hop progress channel
/// must still complete and return every batch's items while the injected clock
/// stays before the deadline [ORB-35523].
#[test]
fn one_destination_with_many_batches_completes_under_test_clock() {
    const BATCH_COUNT: usize = 33;
    let workspaces: Vec<String> = (0..(BATCH_COUNT - 1) * WORKSPACES_PER_READ + 1)
        .map(|index| format!("ws_{index:03}"))
        .collect();
    let start = Instant::now();
    let clock = Arc::new(move || start);
    let fleet = Fleet::default();
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: Some(workspaces),
            handler: Arc::new(|batch| {
                candidate_read(vec![item(
                    "pilot_warning",
                    OWNER_MACHINE,
                    &format!("ORB-{batch}"),
                    &format!("fp_{batch}"),
                )])
            }),
        },
    );

    let host = FederatedMcpHost::new(
        vec![Destination::ssh("owner.example", OWNER_MACHINE)],
        Arc::new(fleet.clone()),
    )
    .with_attention_fanout(AttentionFanout {
        budget: Duration::from_secs(20),
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
        host_registry_root: None,
    })
    .with_attention_fanout_clock_for_test(clock);

    let response = attention(&host, json!({"all": true}));
    assert_eq!(response["degraded"], json!([]), "{response}");
    assert_eq!(
        response["hosts"][0]["reachability"], "reachable",
        "{response}"
    );
    assert_eq!(fleet.hops.lock().unwrap().len(), BATCH_COUNT, "{response}");
    assert_eq!(response["counts"]["matching"], BATCH_COUNT, "{response}");
    assert_eq!(response["counts"]["returned"], BATCH_COUNT, "{response}");
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), BATCH_COUNT, "{response}");
    let expected_tasks: Vec<String> = (1..=BATCH_COUNT)
        .map(|batch| format!("ORB-{batch}"))
        .collect();
    let mut returned_tasks: Vec<String> = items
        .iter()
        .map(|entry| entry["refs"]["task_id"].as_str().unwrap().to_string())
        .collect();
    returned_tasks.sort();
    let mut sorted_expected = expected_tasks;
    sorted_expected.sort();
    assert_eq!(returned_tasks, sorted_expected, "{response}");
}

#[test]
fn selector_refusals_are_distinct_from_unreachable_attention_destinations() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    for remote in [false, true] {
        fleet.set(OWNER_MACHINE, Behaviour::SelectorRefusal { remote });
        let response = attention(&mux(&fleet, Duration::from_secs(20)), json!({}));
        assert_eq!(
            response["hosts"][0]["reachability"], "reachable",
            "{response}"
        );
        assert_eq!(
            response["hosts"][1]["reachability"], "reachable",
            "{response}"
        );
        assert_eq!(kinds(&response), ["host_unhealthy"], "{response}");
        assert_eq!(
            response["items"][0]["detail"]["cause"], "attention_read_refused",
            "{response}"
        );
        assert_eq!(
            response["degraded"][0]["code"], "attention_read_refused",
            "{response}"
        );
        let reason = response["items"][0]["reason"].as_str().unwrap();
        assert!(reason.contains("attention read refused"), "{response}");
        assert!(reason.contains("workspace selector"), "{response}");
        assert!(!reason.contains("unreachable"), "{response}");
    }
}

fn session_on_follower() -> ToolSessionContext {
    ToolSessionContext {
        workspace: Some(format!("{FOLLOWER_MACHINE}/ws_orbit")),
        ..ToolSessionContext::default()
    }
}

fn attention_as(mux: &FederatedMcpHost, input: Value, session: ToolSessionContext) -> Value {
    mux.call_tool("orbit_attention", input, session)
        .expect("the fan-out answers even when a host does not")
}

/// The 2026-11-08 federated read: a session bound to the follower's checkout,
/// `host` plus `all`, and a workspace filter, all came back empty with nothing
/// degraded. The owner must be read, and the workspace filter must survive.
#[test]
fn a_bound_session_host_filter_reads_the_owner() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let warning = item("pilot_warning", OWNER_MACHINE, "ORB-23322", "fp_warn");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::Answer(candidate_read(vec![warning])),
    );
    let mux = mux(&fleet, Duration::from_secs(20));
    let session = session_on_follower();

    let response = attention_as(
        &mux,
        json!({
            "host": "dk-server-2",
            "kind": ["pilot_warning", "pilot_hold"],
            "all": true,
        }),
        session.clone(),
    );
    assert!(
        !(response["items"].as_array().unwrap().is_empty()
            && response["degraded"].as_array().unwrap().is_empty()),
        "an unread owner must not look all-clear: {response}"
    );
    assert_eq!(kinds(&response), ["pilot_warning"], "{response}");
    assert_eq!(response["items"][0]["host"]["machine_id"], OWNER_MACHINE);
    let hops = fleet.hops.lock().unwrap().clone();
    assert!(
        hops.iter().any(|(machine, hop)| {
            machine == OWNER_MACHINE
                && hop["candidate_read"] == true
                && hop["workspace"] == json!(["ws_orbit"])
        }),
        "the owner was not read: {hops:?}"
    );

    fleet.hops.lock().unwrap().clear();
    let mut silent = candidate_read(vec![]);
    // An older destination omits workspace coverage entirely; an explicit
    // empty echo instead means it opened nothing and must stay empty
    // [ORB-35704].
    silent["filters"]
        .as_object_mut()
        .unwrap()
        .remove("workspace");
    fleet.set(OWNER_MACHINE, Behaviour::Answer(silent));
    let filtered = attention_as(
        &mux,
        json!({"workspace": "ws_orbit", "host": "dk-server-2"}),
        session.clone(),
    );
    let echoed = filtered["filters"]["workspace"].as_array().unwrap();
    assert!(
        echoed
            .iter()
            .any(|workspace| { workspace["id"] == "ws_orbit" || workspace["name"] == "orbit" }),
        "the workspace filter was dropped: {filtered}"
    );
    let message = filtered["message"].as_str().unwrap();
    assert!(
        message.contains("dk-server-2") && message.contains("orbit"),
        "an empty result must name the hosts and workspaces read: {message}"
    );
    assert!(
        !(filtered["items"].as_array().unwrap().is_empty()
            && filtered["degraded"].as_array().unwrap().is_empty()
            && !message.contains("dk-server-2")),
        "{filtered}"
    );

    fleet.hops.lock().unwrap().clear();
    fleet.set(
        OWNER_MACHINE,
        Behaviour::Answer(candidate_read(vec![item(
            "pilot_warning",
            OWNER_MACHINE,
            "ORB-23322",
            "fp_warn",
        )])),
    );
    let qualified = attention_as(
        &mux,
        json!({
            "workspace": format!("{FOLLOWER_MACHINE}/ws_orbit"),
            "host": "dk-server-2",
        }),
        session,
    );
    assert_eq!(kinds(&qualified), ["pilot_warning"], "{qualified}");
    let hops = fleet.hops.lock().unwrap().clone();
    assert!(
        hops.iter().any(|(machine, hop)| {
            machine == OWNER_MACHINE
                && hop["workspace"] == json!(["ws_orbit"])
                && hop["candidate_read"] == true
        }),
        "a replica selector must still read the owner: {hops:?}"
    );
}

/// A workspace whose owner is not among the destinations is a blind spot, not
/// an empty page. The host filter is what kept the owner out.
#[test]
fn an_unread_owner_of_a_named_workspace_is_degraded() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let mux = FederatedMcpHost::new(
        vec![Destination::local(FOLLOWER_MACHINE, "mac")],
        Arc::new(fleet.clone()),
    )
    .with_attention_fanout(AttentionFanout {
        budget: Duration::from_secs(20),
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
        host_registry_root: None,
    });
    let response = attention(
        &mux,
        json!({"workspace": "ws_orbit", "kind": ["pilot_warning"]}),
    );
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded.iter().any(|entry| {
            entry["code"] == "source_unavailable"
                && entry["scope"] == "host:dk-server-2"
                && entry["message"]
                    .as_str()
                    .unwrap()
                    .contains("owns workspace 'orbit'")
        }),
        "the unread owner is missing from degraded: {response}"
    );
    let message = response["message"].as_str().unwrap();
    assert!(
        message.starts_with("No items found; ") && message.contains("could not be read"),
        "an empty list with an unread owner is not all-clear: {message}"
    );
}

/// A wait grant is minted by one host's own session, so a fan-out refuses it
/// before any hop: no destination is read, and none is marked unhealthy for a
/// refusal this mux caused. A `wait_grant: false` is no grant and never reaches
/// a hop [ORB-27452].
#[test]
fn a_fan_out_refuses_a_wait_grant_before_any_hop() {
    let fleet = Fleet::default();
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    fleet.set(OWNER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let mux = mux(&fleet, Duration::from_secs(20));

    for input in [
        json!({"all": true, "wait_grant": true}),
        json!({"host": "dk-server-2", "wait_grant": true}),
        json!({"workspace": "ws_orbit", "wait_grant": true}),
    ] {
        let error = mux
            .call_tool(
                "orbit_attention",
                input.clone(),
                ToolSessionContext::default(),
            )
            .expect_err("a fan-out must refuse a wait grant");
        match &error {
            OrbitError::RemoteTool { code, .. } => {
                assert_eq!(code.as_str(), "wait_grant_not_permitted", "{input}");
            }
            other => panic!("{input}: expected wait_grant_not_permitted, got {other:?}"),
        }
    }
    assert!(
        fleet.hops.lock().unwrap().is_empty(),
        "a refused grant reached a hop: {:?}",
        fleet.hops.lock().unwrap()
    );

    attention(&mux, json!({"all": true, "wait_grant": false}));
    let hops = fleet.hops.lock().unwrap().clone();
    assert!(!hops.is_empty(), "the non-grant read fanned out no hop");
    assert!(
        hops.iter().all(|(_, hop)| hop.get("wait_grant").is_none()),
        "a hop carried wait_grant: {hops:?}"
    );
}

/// The reading host itself behind an SSH-only probe is left out of the
/// fan-out before any hop, never reported as unreachable, while a genuinely
/// down remote is still `host_unhealthy` [ORB-28012] [ORB-28043].
#[test]
fn local_destination_behind_ssh_probe_is_left_out_not_unreachable() {
    use orbit_mcp::federated::federated_membership;
    use orbit_registry::hosts::HostRoute;

    const LOCAL_MACHINE: &str = "hm_reader";
    let destinations = federated_membership(
        LOCAL_MACHINE,
        "mac",
        vec![HostRoute {
            ssh: "owner.example".to_string(),
            machine_id: OWNER_MACHINE.to_string(),
        }],
    );
    assert!(
        destinations
            .iter()
            .any(|destination| destination.machine_id == LOCAL_MACHINE && destination.is_local()),
        "the registry membership includes the reading host itself: {destinations:?}"
    );
    assert!(
        destinations
            .iter()
            .any(|destination| destination.machine_id == OWNER_MACHINE && !destination.is_local()),
        "the registry membership includes the remote: {destinations:?}"
    );

    let fleet = Fleet {
        ssh_only: true,
        ..Fleet::default()
    };
    // Even a reader that would answer is never opened: an SSH-only probe has no route to it.
    fleet.set(LOCAL_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    fleet.set(OWNER_MACHINE, Behaviour::Down);
    let mux = FederatedMcpHost::new(destinations, Arc::new(fleet.clone())).with_attention_fanout(
        AttentionFanout {
            budget: Duration::from_secs(20),
            host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
            host_registry_root: None,
        },
    );

    let response = attention(&mux, json!({"all": true}));
    assert!(
        !fleet
            .hops
            .lock()
            .unwrap()
            .iter()
            .any(|(machine, _)| machine == LOCAL_MACHINE),
        "the SSH-only probe opened the reading host: {:?}",
        fleet.hops.lock().unwrap()
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        !degraded.iter().any(|entry| {
            entry["message"]
                .as_str()
                .is_some_and(|message| message.contains(LOCAL_MACHINE))
        }),
        "the reading host itself is degraded: {response}"
    );
    assert_eq!(
        degraded.len(),
        1,
        "only the down remote is degraded: {response}"
    );
    assert_eq!(degraded[0]["code"], "unreachable_destination", "{response}");

    let items = response["items"].as_array().unwrap();
    assert!(
        !items.iter().any(|item| {
            item["host"]["machine_id"] == LOCAL_MACHINE && item["kind"] == "host_unhealthy"
        }),
        "the reading host itself is host_unhealthy: {response}"
    );
    assert_eq!(kinds(&response), ["host_unhealthy"], "{response}");
    assert_eq!(items[0]["host"]["machine_id"], OWNER_MACHINE, "{response}");
    assert_eq!(
        items[0]["detail"]["cause"], "unreachable_destination",
        "{response}"
    );
}

/// A reader the probe can open is read in-process, so its failure is reported
/// even when the failure's wording repeats the SSH-only refusal. Only the
/// probe's transport leaves a destination out, so rewording a failure can
/// neither hide a local read failure nor create one [ORB-28043].
#[test]
fn local_read_failure_is_reported_even_when_its_text_repeats_the_ssh_refusal() {
    use orbit_mcp::federated::federated_membership;
    use orbit_registry::hosts::HostRoute;

    const LOCAL_MACHINE: &str = "hm_reader";
    let destinations = federated_membership(
        LOCAL_MACHINE,
        "mac",
        vec![HostRoute {
            ssh: "owner.example".to_string(),
            machine_id: OWNER_MACHINE.to_string(),
        }],
    );
    let fleet = Fleet::default();
    fleet.set(LOCAL_MACHINE, Behaviour::LocalOpenRefused);
    fleet.set(OWNER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    let mux = FederatedMcpHost::new(destinations, Arc::new(fleet.clone())).with_attention_fanout(
        AttentionFanout {
            budget: Duration::from_secs(20),
            host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
            host_registry_root: None,
        },
    );

    let response = attention(&mux, json!({"all": true}));
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded.iter().any(|entry| {
            entry["scope"] == "host:mac" && entry["code"] == "unreachable_destination"
        }),
        "the reader's own failed open must be degraded: {response}"
    );
    let items = response["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| {
            item["host"]["machine_id"] == LOCAL_MACHINE
                && item["kind"] == "host_unhealthy"
                && item["detail"]["cause"] == "unreachable_destination"
        }),
        "the reader's own failed open must be host_unhealthy: {response}"
    );
}

/// When a destination lists an available workspace and a stale selector in
/// the same batch and refuses the stale one, splitting the batch delivers the
/// available workspace's items alongside the refusal diagnostic.
#[test]
fn available_workspace_survives_a_stale_selector_in_the_same_batch() {
    for workspaces in [
        vec!["ws_orbit".to_string(), "ws_stale".to_string()],
        vec!["ws_stale".to_string(), "ws_orbit".to_string()],
    ] {
        let fleet = Fleet::default();
        fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
        let warning = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
        fleet.set(
            OWNER_MACHINE,
            Behaviour::ScriptedCalls {
                workspaces: workspaces.clone(),
                handler: Arc::new(move |arguments| {
                    let batch = arguments["workspace"].as_array().unwrap();
                    if batch.iter().any(|ws| ws == "ws_stale") {
                        return Err(OrbitError::unknown_workspace_selector("ws_stale"));
                    }
                    Ok(candidate_read(vec![warning.clone()]))
                }),
            },
        );
        let response = attention(&mux(&fleet, Duration::from_secs(20)), json!({"all": true}));
        let mut got = kinds(&response);
        got.sort_unstable();
        assert_eq!(
            got,
            ["host_unhealthy", "pilot_warning"],
            "available workspace must survive stale sibling for {workspaces:?}: {response}"
        );
        let pilot = response["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "pilot_warning")
            .unwrap();
        assert_eq!(
            pilot["workspace"]["selector"],
            format!("{OWNER_MACHINE}/ws_orbit"),
            "{response}"
        );
        let unhealthy = response["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "host_unhealthy")
            .unwrap();
        assert_eq!(
            unhealthy["detail"]["cause"], "attention_read_refused",
            "{response}"
        );
        assert!(
            unhealthy["reason"].as_str().unwrap().contains("ws_stale"),
            "diagnostic must name the stale selector: {response}"
        );
        let degraded = response["degraded"].as_array().unwrap();
        assert!(
            degraded.iter().any(|entry| {
                entry["code"] == "attention_read_refused"
                    && entry["message"].as_str().unwrap().contains("ws_stale")
            }),
            "degraded must diagnose the unavailable scope: {response}"
        );
        assert!(
            response["hosts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|host| host["reachability"] == "reachable"),
            "a selector refusal leaves the destination reachable: {response}"
        );
        let echoed = response["filters"]["workspace"].as_array().unwrap();
        assert!(
            echoed.iter().any(|ws| ws["id"] == "ws_orbit"),
            "available workspace must be echoed: {response}"
        );
    }
}

/// When a destination refuses a batch containing a checkout with an open error
/// (`WorkspaceError` locally or `workspace_error` remotely), splitting the batch
/// delivers the available sibling alongside `attention_read_refused`.
#[test]
fn available_workspace_survives_a_checkout_workspace_error_in_the_same_batch() {
    for remote in [false, true] {
        for workspaces in [
            vec!["ws_orbit".to_string(), "ws_rebind".to_string()],
            vec!["ws_rebind".to_string(), "ws_orbit".to_string()],
        ] {
            let fleet = Fleet::default();
            fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
            let warning = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
            fleet.set(
                OWNER_MACHINE,
                Behaviour::ScriptedCalls {
                    workspaces: workspaces.clone(),
                    handler: Arc::new(move |arguments| {
                        let batch = arguments["workspace"].as_array().unwrap();
                        if batch.iter().any(|ws| ws == "ws_rebind") {
                            let msg = "an interrupted checkout rebind needs recovery";
                            if remote {
                                return Err(OrbitError::RemoteTool {
                                    code: "workspace_error".into(),
                                    message: msg.into(),
                                    payload: json!({"code": "workspace_error", "message": msg}),
                                });
                            }
                            return Err(OrbitError::WorkspaceError(msg.into()));
                        }
                        Ok(candidate_read(vec![warning.clone()]))
                    }),
                },
            );
            let response = attention(&mux(&fleet, Duration::from_secs(20)), json!({"all": true}));
            let mut got = kinds(&response);
            got.sort_unstable();
            assert_eq!(
                got,
                ["host_unhealthy", "pilot_warning"],
                "available workspace must survive workspace_error sibling for {workspaces:?} (remote={remote}): {response}"
            );
            let unhealthy = response["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["kind"] == "host_unhealthy")
                .unwrap();
            assert_eq!(
                unhealthy["detail"]["cause"], "attention_read_refused",
                "{response}"
            );
            assert!(
                response["hosts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|host| host["reachability"] == "reachable"),
                "workspace_error refusal must leave the destination reachable: {response}"
            );
            assert!(
                response["degraded"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| {
                        entry["code"] == "attention_read_refused"
                            && entry["message"]
                                .as_str()
                                .is_some_and(|m| m.contains("ws_rebind"))
                    }),
                "degraded must identify the refused checkout: {response}"
            );
        }
    }
}

/// Deterministic boundary fixture: one completed workspace and one stalled
/// workspace in the first batch preserve completed items and identify
/// incomplete coverage within the existing outer deadline.
#[test]
fn first_batch_completed_and_stalled_workspace_preserves_items_within_budget() {
    let start = Instant::now();
    let now = Arc::new(Mutex::new(start));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || *now.lock().unwrap())
    };
    let planned_barrier = Arc::new(Barrier::new(2));
    let fleet = Fleet::default();
    let follower_item = item("pilot_hold", FOLLOWER_MACHINE, "ORB-2", "fp_2");
    fleet.set(
        FOLLOWER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: None,
            handler: Arc::new({
                let barrier = Arc::clone(&planned_barrier);
                let follower_item = follower_item.clone();
                move |_| {
                    barrier.wait();
                    candidate_read(vec![follower_item.clone()])
                }
            }),
        },
    );
    let owner_warning = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: Some(vec!["ws_orbit".to_string(), "ws_stalled".to_string()]),
            handler: Arc::new({
                let barrier = Arc::clone(&planned_barrier);
                let now = Arc::clone(&now);
                let owner_warning = owner_warning.clone();
                move |batch| {
                    assert_eq!(batch, 1, "first batch only");
                    barrier.wait();
                    // Advance deterministic time inside the 20s outer deadline
                    // as the destination hits its 12s per-workspace bound.
                    *now.lock().unwrap() = start + Duration::from_secs(12);
                    let mut body = candidate_read(vec![owner_warning.clone()]);
                    body["degraded"] = json!([{
                        "scope": "workspace:ws_stalled",
                        "kind": "pilot_warning",
                        "code": "source_timeout",
                        "message":
                            "workspace 'ws_stalled' attention read did not complete within 12s"
                    }]);
                    body
                }
            }),
        },
    );

    let host = mux(&fleet, Duration::from_secs(20)).with_attention_fanout_clock_for_test(clock);
    let first = attention(&host, json!({"all": true}));

    let mut got = kinds(&first);
    got.sort_unstable();
    assert_eq!(
        got,
        ["pilot_hold", "pilot_warning"],
        "completed workspace items must survive a stalled sibling in the first batch: {first}"
    );
    let degraded = first["degraded"].as_array().unwrap();
    assert!(
        degraded.iter().any(|entry| {
            entry["scope"] == "workspace:ws_stalled" && entry["code"] == "source_timeout"
        }),
        "incomplete coverage must be diagnosed in degraded: {first}"
    );
    let echoed = first["filters"]["workspace"].as_array().unwrap();
    assert!(
        echoed.iter().any(|ws| ws["id"] == "ws_orbit")
            && !echoed.iter().any(|ws| ws["id"] == "ws_stalled"),
        "only the completed workspace should be echoed as read: {first}"
    );

    // When the stalled workspace recovers on the next poll, seen items stay
    // suppressed and only the newly surfaced item is returned.
    let mut stalled_item = item("pilot_warning", OWNER_MACHINE, "ORB-3", "fp_3");
    stalled_item["workspace"] = json!({"id": "ws_stalled", "name": "stalled"});
    fleet.set(
        OWNER_MACHINE,
        Behaviour::Answer(candidate_read(vec![owner_warning, stalled_item])),
    );
    fleet.set(
        FOLLOWER_MACHINE,
        Behaviour::Answer(candidate_read(vec![follower_item])),
    );
    let recovered = attention(
        &host,
        json!({"all": true, "since": first["cursor"]["next"]}),
    );
    assert_eq!(kinds(&recovered), ["pilot_warning"], "{recovered}");
    assert_eq!(
        recovered["items"][0]["refs"]["task_id"], "ORB-3",
        "{recovered}"
    );
    assert_eq!(recovered["counts"]["unchanged"], 2, "{recovered}");
}

/// A later failure must not erase a refusal or an earlier successful read.
#[test]
fn refusal_survives_later_transport_failure_or_deadline() {
    for mode in ["transport", "deadline", "deadline_on_refusal"] {
        let start = Instant::now();
        let now = Arc::new(Mutex::new(start));
        let fleet = Fleet::default();
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let warning = item("pilot_warning", OWNER_MACHINE, "ORB-1", "fp_1");
        fleet.set(
            OWNER_MACHINE,
            Behaviour::ScriptedCalls {
                workspaces: vec!["ws_orbit".into(), "ws_stale".into(), "ws_later".into()],
                handler: Arc::new({
                    let release = Arc::clone(&release);
                    let now = Arc::clone(&now);
                    move |arguments| {
                        let batch = arguments["workspace"].as_array().unwrap();
                        if batch.len() > 1 {
                            return Err(OrbitError::InvalidInput("split batch".into()));
                        }
                        match batch[0].as_str().unwrap() {
                            "ws_orbit" => Ok(candidate_read(vec![warning.clone()])),
                            "ws_stale" => {
                                if mode == "deadline_on_refusal" {
                                    *now.lock().unwrap() = start + Duration::from_secs(21);
                                }
                                Err(OrbitError::unknown_workspace_selector("ws_stale"))
                            }
                            "ws_later" if mode == "deadline" => {
                                let (lock, wake) = &*release;
                                let mut released = lock.lock().unwrap();
                                while !*released {
                                    released = wake.wait(released).unwrap();
                                }
                                finished_tx.send(()).unwrap();
                                Err(OrbitError::UnreachableDestination("transport lost".into()))
                            }
                            "ws_later" => {
                                Err(OrbitError::UnreachableDestination("transport lost".into()))
                            }
                            other => panic!("unexpected workspace {other}"),
                        }
                    }
                }),
            },
        );
        let host = FederatedMcpHost::new(
            vec![Destination::ssh("owner.example", OWNER_MACHINE)],
            Arc::new(fleet),
        )
        .with_attention_fanout(AttentionFanout {
            budget: if mode == "deadline" {
                Duration::from_millis(200)
            } else {
                Duration::from_secs(20)
            },
            host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
            host_registry_root: None,
        });
        let host = if mode == "deadline_on_refusal" {
            host.with_attention_fanout_clock_for_test(Arc::new(move || *now.lock().unwrap()))
        } else {
            host
        };
        let response = attention(&host, json!({"all": true}));
        if mode == "deadline" {
            let (lock, wake) = &*release;
            *lock.lock().unwrap() = true;
            wake.notify_one();
            finished_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let items = response["items"].as_array().unwrap();
        assert!(
            items.iter().any(|entry| entry["kind"] == "pilot_warning"),
            "{response}"
        );
        for cause in ["attention_read_refused", "unreachable_destination"] {
            assert!(
                items.iter().any(|entry| entry["detail"]["cause"] == cause),
                "{response}"
            );
        }
        let degraded = response["degraded"].as_array().unwrap();
        let refusal = degraded
            .iter()
            .find(|entry| entry["code"] == "attention_read_refused")
            .unwrap();
        let reason = refusal["message"].as_str().unwrap();
        assert!(
            reason.contains("ws_stale") && reason.contains("unknown"),
            "{response}"
        );
        let failure = degraded
            .iter()
            .find(|entry| entry["code"] == "unreachable_destination")
            .unwrap();
        let message = failure["message"].as_str().unwrap();
        assert!(
            message.contains("ws_later") && !message.contains("ws_stale"),
            "{response}"
        );
        if mode == "transport" {
            assert!(message.contains("transport lost"), "{response}");
        }
    }
}

/// An explicit empty workspace echo stays empty: when the destination opened
/// no workspace and reports every planned workspace as timed out, the public
/// page must not re-advertise the planned scope as read [ORB-35704].
#[test]
fn explicit_empty_workspace_echo_stays_empty_when_all_planned_workspaces_time_out() {
    let fleet = Fleet::default();
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: Some(vec!["ws_orbit".to_string(), "ws_stalled".to_string()]),
            handler: Arc::new(|batch| {
                assert_eq!(batch, 1, "both planned workspaces fit in one batch");
                json!({
                    "schema_version": 1,
                    "generated_at": "2026-11-02T00:00:00Z",
                    "candidate_read": true,
                    "filters": {"workspace": []},
                    "counts": {"matching": 0, "returned": 0, "truncated": false,
                               "by_kind": {}, "by_severity": {}},
                    "cursor": {"next": "atc1.discarded", "status": "none"},
                    "items": [],
                    "degraded": [
                        {
                            "scope": "workspace:ws_orbit",
                            "kind": "all",
                            "code": "source_timeout",
                            "message": "workspace 'orbit' read timed out"
                        },
                        {
                            "scope": "workspace:ws_stalled",
                            "kind": "all",
                            "code": "source_timeout",
                            "message": "workspace 'stalled' read timed out"
                        }
                    ],
                    "message": "candidate items",
                })
            }),
        },
    );
    let host = FederatedMcpHost::new(
        vec![Destination::ssh("owner.example", OWNER_MACHINE)],
        Arc::new(fleet),
    )
    .with_attention_fanout(AttentionFanout {
        budget: Duration::from_secs(20),
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
        host_registry_root: None,
    });

    let response = attention(&host, json!({"all": true}));

    let echoed = response["filters"]["workspace"].as_array().unwrap();
    assert!(
        echoed.is_empty(),
        "an explicit empty echo means no workspace was opened: {response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    for workspace in ["ws_orbit", "ws_stalled"] {
        assert!(
            degraded.iter().any(|entry| {
                entry["code"] == "source_timeout"
                    && entry["scope"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(workspace)
            }),
            "both timed-out workspaces must stay degraded: {response}"
        );
    }
    assert!(
        response["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["reachability"] == "reachable"),
        "a destination that answered before the outer budget is reachable: {response}"
    );
}

/// A destination that omits workspace coverage still uses the compatibility
/// fallback: the public page echoes the planned scope it actually opened
/// [ORB-23333].
#[test]
fn missing_workspace_echo_falls_back_to_planned_scope() {
    let fleet = Fleet::default();
    fleet.set(
        OWNER_MACHINE,
        Behaviour::ScriptedBatches {
            workspaces: Some(vec!["ws_orbit".to_string(), "ws_stalled".to_string()]),
            handler: Arc::new(|batch| {
                assert_eq!(batch, 1, "both planned workspaces fit in one batch");
                let mut body = candidate_read(vec![]);
                // An older destination echoes no workspace scope at all.
                body.as_object_mut()
                    .unwrap()
                    .get_mut("filters")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("workspace");
                body["degraded"] = json!([
                    {
                        "scope": "workspace:ws_stalled",
                        "kind": "all",
                        "code": "source_timeout",
                        "message": "workspace 'stalled' attention read did not complete within 12s"
                    }
                ]);
                body
            }),
        },
    );
    let host = FederatedMcpHost::new(
        vec![Destination::ssh("owner.example", OWNER_MACHINE)],
        Arc::new(fleet),
    )
    .with_attention_fanout(AttentionFanout {
        budget: Duration::from_secs(20),
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "dk-server-2".to_string())]),
        host_registry_root: None,
    });

    let response = attention(&host, json!({"all": true}));

    let echoed = response["filters"]["workspace"].as_array().unwrap();
    let mut ids: Vec<&str> = echoed
        .iter()
        .map(|workspace| workspace["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        ["ws_orbit", "ws_stalled"],
        "a missing echo falls back to the planned scope: {response}"
    );
    assert!(
        response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["code"] == "source_timeout"),
        "degradation must survive the fallback: {response}"
    );
}

fn skew_snapshot(
    machine_id: &str,
    binary_version: &str,
    protocol_fingerprint: &str,
    workspaces: Vec<orbit_types::workspace::Workspace>,
) -> DestinationSnapshot {
    DestinationSnapshot {
        machine_id: machine_id.to_string(),
        host: orbit_mcp::HostFacts {
            machine_id: machine_id.to_string(),
            binary_version: Some(binary_version.to_string()),
            protocol_fingerprint: Some(protocol_fingerprint.to_string()),
            ..Default::default()
        },
        workspaces,
        ..Default::default()
    }
}

fn skew_mux(local: DestinationSnapshot, remote: DestinationSnapshot) -> FederatedMcpHost {
    let local_id = local.machine_id.clone();
    let remote_id = remote.machine_id.clone();
    let snapshots = HashMap::from([(local_id.clone(), local), (remote_id.clone(), remote)]);
    FederatedMcpHost::new(
        vec![
            Destination::local(&local_id, "local"),
            Destination::ssh("peer.example", &remote_id),
        ],
        Arc::new(SkewProbe { snapshots }),
    )
    .with_attention_fanout(AttentionFanout {
        budget: Duration::from_secs(20),
        host_names: BTreeMap::from([(remote_id, "peer".to_string())]),
        host_registry_root: None,
    })
}

/// A `version_skew` between independent owners (neither host follows a
/// workspace owned by the other) must not mark work as stopped or wait for
/// the operator; only an owner/follower pair with differing pull protocols
/// sets `work_stopped: true` and `awaits: operator`.
#[test]
fn version_skew_marks_work_stopped_only_for_owner_and_follower_with_differing_protocols() {
    // 1. Independent owners with differing binary and protocol: agent waits.
    let independent = skew_mux(
        skew_snapshot(
            FOLLOWER_MACHINE,
            "1.0.0",
            "proto_a",
            vec![workspace("ws_local", Some(FOLLOWER_MACHINE))],
        ),
        skew_snapshot(
            OWNER_MACHINE,
            "2.0.0",
            "proto_b",
            vec![workspace("ws_remote", Some(OWNER_MACHINE))],
        ),
    );
    let response = attention(&independent, json!({"all": true}));
    let skew = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["detail"]["cause"] == "version_skew")
        .unwrap_or_else(|| panic!("expected version_skew item: {response}"));
    assert_eq!(skew["detail"]["work_stopped"], false, "{response}");
    assert_eq!(skew["awaits"], "agent", "{response}");
    assert_eq!(skew["severity"], "critical", "{response}");

    // 2. Local follows remote owner with differing protocol: operator waits.
    let local_follows = skew_mux(
        skew_snapshot(
            FOLLOWER_MACHINE,
            "1.0.0",
            "proto_a",
            vec![workspace("ws_shared", Some(OWNER_MACHINE))],
        ),
        skew_snapshot(
            OWNER_MACHINE,
            "2.0.0",
            "proto_b",
            vec![workspace("ws_shared", Some(OWNER_MACHINE))],
        ),
    );
    let response = attention(&local_follows, json!({"all": true}));
    let skew = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["detail"]["cause"] == "version_skew")
        .unwrap_or_else(|| panic!("expected version_skew item: {response}"));
    assert_eq!(skew["detail"]["work_stopped"], true, "{response}");
    assert_eq!(skew["awaits"], "operator", "{response}");
    assert_eq!(skew["severity"], "critical", "{response}");

    // 3. Remote follows local owner with differing protocol: operator waits.
    let remote_follows = skew_mux(
        skew_snapshot(
            FOLLOWER_MACHINE,
            "1.0.0",
            "proto_a",
            vec![workspace("ws_owned", Some(FOLLOWER_MACHINE))],
        ),
        skew_snapshot(
            OWNER_MACHINE,
            "2.0.0",
            "proto_b",
            vec![workspace("ws_owned", Some(FOLLOWER_MACHINE))],
        ),
    );
    let response = attention(&remote_follows, json!({"all": true}));
    let skew = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["detail"]["cause"] == "version_skew")
        .unwrap_or_else(|| panic!("expected version_skew item: {response}"));
    assert_eq!(skew["detail"]["work_stopped"], true, "{response}");
    assert_eq!(skew["awaits"], "operator", "{response}");
    assert_eq!(skew["severity"], "high", "{response}");

    // 4. Owner/follower pair with differing binary only (same protocol): agent waits.
    let same_proto = skew_mux(
        skew_snapshot(
            FOLLOWER_MACHINE,
            "1.0.0",
            "proto_a",
            vec![workspace("ws_shared", Some(OWNER_MACHINE))],
        ),
        skew_snapshot(
            OWNER_MACHINE,
            "2.0.0",
            "proto_a",
            vec![workspace("ws_shared", Some(OWNER_MACHINE))],
        ),
    );
    let response = attention(&same_proto, json!({"all": true}));
    let skew = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["detail"]["cause"] == "version_skew")
        .unwrap_or_else(|| panic!("expected version_skew item: {response}"));
    assert_eq!(skew["detail"]["work_stopped"], false, "{response}");
    assert_eq!(skew["awaits"], "agent", "{response}");
}

#[test]
fn federated_view_short_strips_view_on_hops_and_projects_merged_page() {
    let fleet = Fleet::default();
    let mut verbose = item("blocked", OWNER_MACHINE, "ORB-42", "fp-42");
    verbose["reason"] = json!("line one\n  line two");
    verbose["reason_full"] = json!("full extended reason text");
    verbose["detail"] = json!({"blocker_kind": "dependency"});
    verbose["awaits"] = json!("operator");
    let mut act = item("act_open", OWNER_MACHINE, "ORB-holder", "fp-act");
    act["workspace"] = json!({"id": null, "name": null});
    act["host"] = json!({"machine_id": OWNER_MACHINE, "name": ""});
    act["refs"] = json!({"decision_id": "dr-99", "task_id": "ORB-holder"});
    act["age_seconds"] = Value::Null;
    act["since"] = json!("2026-11-02T00:00:00Z");
    let mut body = candidate_read(vec![verbose, act]);
    body["degraded"] = json!([
        {
            "scope": "workspace:ws_orbit",
            "kind": "ci_red",
            "code": "source_timeout",
            "awaits": "agent",
            "message": "verbose timeout diagnostic"
        }
    ]);
    fleet.set(FOLLOWER_MACHINE, Behaviour::Answer(candidate_read(vec![])));
    fleet.set(OWNER_MACHINE, Behaviour::Answer(body));
    let host = mux(&fleet, Duration::from_secs(20));

    let short = attention(&host, json!({"all": true, "view": "short"}));
    // Hops must never receive `view`, so older destinations and candidate reads work.
    for (_, sent) in fleet.hops.lock().unwrap().iter() {
        assert!(
            sent.get("view").is_none(),
            "hop must strip view before forwarding: {sent}"
        );
    }
    let top = short.as_object().expect("short object");
    assert_eq!(top.len(), 4, "{short}");
    for omitted in [
        "filters",
        "message",
        "hosts",
        "acknowledged",
        "schema_version",
        "generated_at",
    ] {
        assert!(
            !top.contains_key(omitted),
            "short leaked {omitted}: {short}"
        );
    }
    assert_eq!(
        short["degraded"],
        json!([{"scope": "workspace:ws_orbit", "kind": "ci_red", "code": "source_timeout"}])
    );
    assert_eq!(short["items"].as_array().unwrap().len(), 2);
    let compact = &short["items"][0];
    assert_eq!(
        compact,
        &json!({
            "severity": "medium",
            "kind": "blocked",
            "awaits": "operator",
            "workspace": "orbit",
            "host": OWNER_MACHINE,
            "ref": "ORB-42",
            "age_s": 3600,
            "reason": "line one line two"
        })
    );
    assert_eq!(
        short["items"][1],
        json!({
            "severity": "medium",
            "kind": "act_open",
            "awaits": "operator",
            "workspace": null,
            "host": OWNER_MACHINE,
            "ref": "dr-99",
            "age_s": null,
            "reason": "ORB-holder holds a warning"
        })
    );
    for omitted in ["reason_full", "next", "detail", "fingerprint", "task"] {
        assert!(
            compact.get(omitted).is_none(),
            "compact item leaked {omitted}: {compact}"
        );
    }
    assert!(short["cursor"]["next"].as_str().is_some());
    assert_eq!(short["counts"]["returned"], 2);
    assert!(
        host.call_tool(
            "orbit_attention",
            json!({"all": true, "view": "compact"}),
            ToolSessionContext::default(),
        )
        .is_err(),
        "unknown view must be rejected"
    );

    // Default call without `view` keeps the full envelope intact.
    let full = attention(&host, json!({"all": true}));
    assert!(full.get("filters").is_some(), "{full}");
    assert!(full.get("message").is_some(), "{full}");
    assert!(full["items"][0].get("next").is_some(), "{full}");
    assert!(full["items"][0].get("detail").is_some(), "{full}");
    assert!(full["items"][0].get("fingerprint").is_some(), "{full}");
    assert!(full["items"][0].get("task").is_some(), "{full}");
    assert!(full["degraded"][0].get("message").is_some(), "{full}");
}
