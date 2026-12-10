//! The hops of one `orbit.attention` fan-out: a thread per destination, each
//! reading the destination's in-scope workspaces in batches, one candidate
//! read per batch, all under one outer deadline.
//!
//! Each batch's answer is reported the moment it lands, so a destination
//! still reading at the deadline keeps what it already delivered: the caller
//! gets those items beside the host's `host_unhealthy`, not the host alone.

use orbit_common::{OrbitError, RemoteToolCode};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workspace::WorkspaceStatus;
use serde_json::{Value, json};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use super::attention_aggregate::{ATTENTION_TOOL, in_scope};
use super::config::Destination;
use super::host::{confirm_pinned_identity, tool_on_surface, unsupported_arguments};
use super::probe::{DestinationProbe, DestinationSnapshot};

/// Routing identity of a destination that did not answer, timed out, or
/// answered under another `machine_id` than its pin.
pub(super) const UNREACHABLE: &str = "unreachable_destination";

/// Routing identity of a reachable destination whose binary lacks the tool.
pub(super) const TOOL_MISSING: &str = "tool_not_on_this_host";

/// A destination answered, but refused the read's input (including its scope).
pub(super) const READ_REFUSED: &str = "attention_read_refused";

/// Progress messages each hop may have in flight before the fan-out takes
/// them, per destination. A full channel only makes a hop wait for the
/// fan-out, which keeps receiving until the deadline and then drops it.
const PROGRESS_PER_HOP: usize = 4;

/// Workspaces one candidate read carries.
///
/// A destination reads the workspaces of one call side by side, as many at
/// once as this, so a host's whole fleet costs about one workspace's read.
/// One read per workspace, one after another, put a 16-workspace host past
/// the fan-out budget [ORB-35142]. A larger fleet still delivers batch by
/// batch.
const WORKSPACES_PER_READ: usize = 16;

#[cfg(feature = "test-support")]
pub(super) type FanoutClock = Arc<dyn Fn() -> Instant + Send + Sync>;

type OptionalFanoutClock = Option<Arc<dyn Fn() -> Instant + Send + Sync>>;

/// One destination's outcome.
pub(super) enum HopOutcome {
    /// The destination answered every candidate read, one body per read.
    Answered {
        snapshot: DestinationSnapshot,
        bodies: Vec<Value>,
    },
    /// The destination lists none of the named workspaces.
    OutOfScope { snapshot: DestinationSnapshot },
    /// The destination could not be read whole; `cause` is its routing
    /// identity. `delivered` holds the candidate reads it answered first.
    Failed {
        cause: &'static str,
        message: String,
        snapshot: Option<DestinationSnapshot>,
        delivered: Vec<Value>,
    },
}

/// What a hop reports, in order: its plan once discovery confirmed the
/// destination, each candidate read as it lands, then its outcome.
enum HopProgress {
    Planned {
        snapshot: DestinationSnapshot,
        workspaces: Vec<String>,
    },
    /// One candidate read's body and how many planned workspaces it covered.
    Read {
        body: Value,
        workspaces: usize,
    },
    Done(HopOutcome),
}

/// What the fan-out holds for one hop when the deadline comes.
#[derive(Default)]
struct HopSlot {
    planned: Option<(DestinationSnapshot, Vec<String>)>,
    delivered: Vec<Value>,
    /// Planned workspaces the delivered reads covered.
    read: usize,
    done: Option<HopOutcome>,
}

impl HopSlot {
    /// A hop still reading at the deadline: unreachable for this call, with
    /// whatever it delivered and the workspaces it did not reach.
    fn timed_out(self, budget: Duration) -> HopOutcome {
        let base = format!(
            "did not answer within the {}s attention fan-out budget",
            budget.as_secs_f64()
        );
        let (message, snapshot) = match self.planned {
            Some((snapshot, workspaces)) => (
                format_unread_tail(base, self.read, &workspaces),
                Some(snapshot),
            ),
            None => (base, None),
        };
        HopOutcome::Failed {
            cause: UNREACHABLE,
            message,
            snapshot,
            delivered: self.delivered,
        }
    }
}

fn format_unread_tail(mut message: String, read: usize, workspaces: &[String]) -> String {
    if !workspaces.is_empty() {
        // Reads run in plan order, so the unread ones are the tail.
        let read = read.min(workspaces.len());
        message.push_str(&format!(
            "; read {read} of {} workspaces, not {}",
            workspaces.len(),
            workspaces[read..].join(", ")
        ));
    }
    message
}

/// Run every hop on its own thread and wait at most `budget` for all of
/// them. A hop still running at the deadline is unreachable for this call
/// but keeps the candidate reads it delivered; its thread finishes on its
/// in-flight read's transport timeout and then stops: it reads no further
/// workspace once the fan-out has returned, so one slow host never holds the
/// others nor piles up reads on itself across polls.
pub(super) fn fan_out(
    probe: Arc<dyn DestinationProbe>,
    destinations: &[Destination],
    hop: &Value,
    selectors: &[String],
    context: &ToolSessionContext,
    budget: Duration,
) -> Vec<HopOutcome> {
    fan_out_with_clock_opt(probe, destinations, hop, selectors, context, budget, None)
}

#[cfg(feature = "test-support")]
pub(super) fn fan_out_with_clock(
    probe: Arc<dyn DestinationProbe>,
    destinations: &[Destination],
    hop: &Value,
    selectors: &[String],
    context: &ToolSessionContext,
    budget: Duration,
    clock: &FanoutClock,
) -> Vec<HopOutcome> {
    fan_out_with_clock_opt(
        probe,
        destinations,
        hop,
        selectors,
        context,
        budget,
        Some(Arc::clone(clock)),
    )
}

fn fan_out_with_clock_opt(
    probe: Arc<dyn DestinationProbe>,
    destinations: &[Destination],
    hop: &Value,
    selectors: &[String],
    context: &ToolSessionContext,
    budget: Duration,
    clock: OptionalFanoutClock,
) -> Vec<HopOutcome> {
    let current_time = {
        let clock = clock.clone();
        move || clock.as_ref().map_or_else(Instant::now, |now| now())
    };
    let deadline = current_time() + budget;
    let (sender, receiver) =
        mpsc::sync_channel(destinations.len().max(1).saturating_mul(PROGRESS_PER_HOP));
    let mut handles = Vec::new();
    for (index, destination) in destinations.iter().enumerate() {
        let hop_sender = sender.clone();
        let probe = Arc::clone(&probe);
        let destination = destination.clone();
        let hop = hop.clone();
        let selectors = selectors.to_vec();
        let context = context.clone();
        let hop_now = current_time.clone();
        let spawned = std::thread::Builder::new()
            .name("attention-hop".into())
            .spawn(move || {
                // The receiver is gone once the deadline passed; a send then
                // fails at once instead of waiting. A hop reads on only while
                // its report still lands before the deadline.
                let report =
                    |progress| hop_sender.send((index, progress)).is_ok() && hop_now() < deadline;
                let outcome = read_destination(
                    probe.as_ref(),
                    &destination,
                    hop,
                    &selectors,
                    context,
                    &report,
                );
                report(HopProgress::Done(outcome));
            });
        match spawned {
            Ok(handle) => {
                if clock.is_some() {
                    handles.push(handle);
                }
            }
            Err(error) => {
                let _ = sender.send((
                    index,
                    HopProgress::Done(HopOutcome::Failed {
                        cause: UNREACHABLE,
                        message: format!("could not start the read: {error}"),
                        snapshot: None,
                        delivered: Vec::new(),
                    }),
                ));
            }
        }
    }
    drop(sender);
    if clock.is_some() {
        for handle in handles {
            let _ = handle.join();
        }
    }
    let mut slots = (0..destinations.len())
        .map(|_| HopSlot::default())
        .collect::<Vec<_>>();
    let mut pending = destinations.len();
    while pending > 0 {
        let remaining = deadline.saturating_duration_since(current_time());
        match receiver.recv_timeout(remaining) {
            Ok((
                index,
                HopProgress::Planned {
                    snapshot,
                    workspaces,
                },
            )) => {
                slots[index].planned = Some((snapshot, workspaces));
            }
            Ok((index, HopProgress::Read { body, workspaces })) => {
                slots[index].delivered.push(body);
                slots[index].read += workspaces;
            }
            Ok((index, HopProgress::Done(outcome))) => {
                if slots[index].done.is_none() {
                    pending -= 1;
                }
                slots[index].done = Some(outcome);
            }
            Err(_) => break,
        }
    }
    slots
        .into_iter()
        .map(|mut slot| match slot.done.take() {
            Some(outcome) => outcome,
            None => slot.timed_out(budget),
        })
        .collect()
}

/// One destination: identity against its pin, the workspaces it lists, the
/// tool and the `candidate_read` argument on its live surface, then one
/// candidate read per batch of in-scope workspaces, each reported as it lands.
///
/// With no workspace named, the scope is every active workspace the
/// destination lists, the set its own `all` read covers; a destination that
/// lists none gets one `all` read.
fn read_destination(
    probe: &dyn DestinationProbe,
    destination: &Destination,
    hop: Value,
    selectors: &[String],
    context: ToolSessionContext,
    report: &dyn Fn(HopProgress) -> bool,
) -> HopOutcome {
    let failed = |cause, error: &dyn std::fmt::Display, snapshot, delivered| HopOutcome::Failed {
        cause,
        message: error.to_string(),
        snapshot,
        delivered,
    };
    let mut session = match probe.open_worker_route(destination, &context) {
        Ok(session) => session,
        Err(error) => return failed(UNREACHABLE, &error, None, Vec::new()),
    };
    let snapshot = match session.snapshot() {
        Ok(snapshot) => snapshot,
        Err(error) => return failed(UNREACHABLE, &error, None, Vec::new()),
    };
    if let Err(error) = confirm_pinned_identity(destination, &snapshot) {
        return failed(UNREACHABLE, &error, None, Vec::new());
    }
    let workspaces = snapshot
        .workspaces
        .iter()
        .filter(|workspace| in_scope(selectors, &snapshot.machine_id, workspace))
        .filter(|workspace| !selectors.is_empty() || workspace.status == WorkspaceStatus::Active)
        .map(|workspace| workspace.id.clone())
        .collect::<Vec<_>>();
    if !selectors.is_empty() && workspaces.is_empty() {
        return HopOutcome::OutOfScope { snapshot };
    }
    match session.advertised_tools() {
        Ok(tools) if tool_on_surface(&tools, ATTENTION_TOOL) => {}
        Ok(_) => {
            return failed(
                TOOL_MISSING,
                &format!(
                    "'{ATTENTION_TOOL}' is not advertised on '{}'",
                    destination.machine_id
                ),
                Some(snapshot),
                Vec::new(),
            );
        }
        Err(error) => return failed(UNREACHABLE, &error, Some(snapshot), Vec::new()),
    }
    // A destination whose schema predates the candidate read gets the public
    // arguments; completeness then judges its body.
    let mut hop = hop;
    if !matches!(
        unsupported_arguments(session.as_mut(), ATTENTION_TOOL, ["candidate_read"]),
        Ok(unsupported) if unsupported.is_empty()
    ) && let Some(object) = hop.as_object_mut()
    {
        object.remove("candidate_read");
    }
    let listening = report(HopProgress::Planned {
        snapshot: snapshot.clone(),
        workspaces: workspaces.clone(),
    });
    if !listening {
        let message = format_unread_tail("attention fan-out ended".to_string(), 0, &workspaces);
        return failed(UNREACHABLE, &message, Some(snapshot), Vec::new());
    }
    let scopes = if workspaces.is_empty() {
        vec![("all", json!(true), 0)]
    } else {
        workspaces
            .chunks(WORKSPACES_PER_READ)
            .map(|batch| ("workspace", json!(batch), batch.len()))
            .collect()
    };
    let total_batches = scopes.len();
    let mut bodies = Vec::new();
    let mut read = 0usize;
    for (batch_index, (key, scope, covered)) in scopes.into_iter().enumerate() {
        let mut call = hop.clone();
        if let Some(object) = call.as_object_mut() {
            object.insert(key.into(), scope);
        }
        match session.call_tool(ATTENTION_TOOL, call, context.clone()) {
            Ok(body) => {
                let listening = report(HopProgress::Read {
                    body: body.clone(),
                    workspaces: covered,
                });
                bodies.push(body);
                read += covered;
                if !listening && batch_index + 1 < total_batches {
                    // Nobody is waiting and planned workspaces remain unread:
                    // fail the hop while keeping what it already delivered.
                    let message = format_unread_tail(
                        "attention fan-out ended".to_string(),
                        read,
                        &workspaces,
                    );
                    return failed(UNREACHABLE, &message, Some(snapshot), bodies);
                }
            }
            Err(error @ OrbitError::ToolNotOnThisHost(_)) => {
                return failed(TOOL_MISSING, &error, Some(snapshot), bodies);
            }
            Err(
                error @ (OrbitError::InvalidInput(_)
                | OrbitError::UnknownWorkspaceSelector(_)
                | OrbitError::RemoteTool {
                    code: RemoteToolCode::InvalidInput,
                    ..
                }),
            ) => return failed(READ_REFUSED, &error, Some(snapshot), bodies),
            Err(error) => return failed(UNREACHABLE, &error, Some(snapshot), bodies),
        }
    }
    HopOutcome::Answered { snapshot, bodies }
}
