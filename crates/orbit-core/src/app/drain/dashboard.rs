//! The dashboard's reads of the drains: the auto drain's readiness, phase,
//! executor readiness and start controls, the backlog and resource
//! forecasts, and fleet readiness.

use chrono::{DateTime, Utc};
use orbit_common::governance::authorization::{
    DASHBOARD_AUTO_DRAIN_APPROVE_PROPOSED, DASHBOARD_AUTO_DRAIN_AUTO_FIX,
    DASHBOARD_AUTO_DRAIN_COMPLETE, DASHBOARD_AUTO_DRAIN_MODE, DASHBOARD_AUTO_DRAIN_STOP,
};
use serde_json::{Value, json};

use crate::app::exec::Operation;
use crate::app::run::Command;
use crate::app::run::exec;
use crate::runtime::Host;
use crate::runtime::host_resource::accuracy::{AccuracySelection, ForecastAccuracy};
use crate::unit;
use crate::unit::backlog_forecast::BacklogForecastHistory;
use crate::unit::crew_pool;
use crate::unit::distributed;
use crate::unit::distributed::drain_entry_admission;
use crate::unit::workspace_auto;
use crate::unit::workspace_auto::FleetReadinessFacts;
use crate::unit::workspace_auto::workspace_auto_readiness_with_detail;
use crate::{DrainEntryPoint, OrbitError};

/// Define dashboard read commands: each is a function building the run
/// command whose result it names, running `$body` over the bound runtime.
macro_rules! dashboard_reads {
    ($(
        $(#[$doc:meta])*
        $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out:ty = $subcommand:literal,
        |$rt:ident| $body:expr;
    )*) => {$(
        $(#[$doc])*
        pub fn $name<'a>($($arg: $ty),*) -> Command<'a, $out> {
            Command::new(Operation::dashboard_read("run", $subcommand), move |core| {
                let $rt = core.run()?;
                $body
            })
        }
    )*};
}

dashboard_reads! {
    /// The keys whose change means an executor's readiness changed.
    executor_readiness_keys() -> Vec<String> = "executor-readiness-keys",
        |rt| workspace_auto::executor_readiness_change_keys(rt.host());
    /// The phase of the workspace's drain.
    drain_phase() -> &'static str = "drain-phase",
        |rt| workspace_auto::workspace_drain_phase(rt.host());
    /// The backlog forecast.
    backlog_forecast(
        history: BacklogForecastHistory,
        concurrency: Option<u32>,
        arrivals: Option<&'a str>,
        refresh: bool,
    ) -> Value = "backlog-forecast",
        |rt| {
            unit::backlog_forecast::serve_backlog_forecast(
                rt,
                history,
                concurrency,
                arrivals,
                refresh,
            )
        };
    /// The forecast's accuracy over a selection, reported at `report_at`.
    forecast_accuracy(selection: AccuracySelection, report_at: DateTime<Utc>) -> ForecastAccuracy
        = "forecast-accuracy",
        |rt| workspace_auto::forecast_accuracy_selected(
            rt.stored(),
            selection,
            report_at,
        );
    /// The facts fleet readiness is judged from.
    fleet_readiness_facts() -> FleetReadinessFacts = "fleet-readiness-facts",
        |rt| Ok(workspace_auto::fleet_readiness_facts(rt.stored()));
    /// This workspace's fleet readiness under `facts`, and the machine that
    /// owns it when this checkout is a replica.
    fleet_readiness(facts: &'a FleetReadinessFacts) -> (Result<Value, OrbitError>, Option<String>)
        = "fleet-readiness",
        |rt| Ok((
            workspace_auto::workspace_fleet_readiness(rt, facts),
            rt.base().replica_owner_machine().map(str::to_string),
        ));
}

/// Read dashboard readiness and available start controls.
pub fn dashboard_readiness<'a>(
    ids: &'a [String],
    detail: Option<&'a str>,
    concurrency: Option<u32>,
    limit: usize,
    crews: &'a [String],
    hosts: Option<&'a orbit_registry::hosts::HostRegistry>,
) -> Command<'a, Value> {
    Command::new(
        Operation::command("run", "readiness")
            .target(Some("workspace"), Some("auto_readiness".into())),
        move |core| {
            let runtime = core.run()?;
            let mut payload = workspace_auto_readiness_with_detail(
                runtime,
                ids,
                detail,
                concurrency,
                limit,
                crews,
            )?;
            payload["start_options"] = drain_start_options(runtime.host(), hosts)?;
            // Whether the caller holds every start control; a read, so
            // nothing is refused.
            let controls_authorized = [
                &DASHBOARD_AUTO_DRAIN_COMPLETE,
                &DASHBOARD_AUTO_DRAIN_APPROVE_PROPOSED,
                &DASHBOARD_AUTO_DRAIN_AUTO_FIX,
                &DASHBOARD_AUTO_DRAIN_STOP,
                &DASHBOARD_AUTO_DRAIN_MODE,
            ]
            .into_iter()
            .all(|control| {
                exec(
                    core,
                    Command::new(
                        Operation::dashboard_read("run", "start-control-access").requires(control),
                        |_| Ok(()),
                    ),
                )
                .is_ok()
            });
            if let Some(object) = payload.as_object_mut() {
                object.insert(
                    "controls_authorized".into(),
                    Value::Bool(controls_authorized),
                );
            }
            Ok(payload)
        },
    )
}

/// What the Start a window composer offers on this checkout: whether it is
/// the workspace's owner (a local drain) or a replica (a pull drain from its
/// owner, with the owner's host name and the selector `--pull` resolves to),
/// the runtime's own refusal for the source this checkout cannot start, the
/// configured crews for `--allow-crew`, the workspace pools each
/// `--<tier>-complexity-crews` override replaces, and the review layer
/// before landing workspace policy applies (`review`, as a run would capture
/// it: `{"timing", "source"}`) [ORB-20510]. A pool configuration the
/// runtime cannot read leaves `complexity_pools` null; submission reports why.
fn drain_start_options(
    runtime: &Host,
    hosts: Option<&orbit_registry::hosts::HostRegistry>,
) -> Result<Value, crate::OrbitError> {
    let workspace_id = runtime
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.logical_workspace_id.clone());
    let owner = runtime.base().replica_owner_machine().map(str::to_string);
    let owner_host = owner.as_deref().and_then(|machine_id| {
        hosts?
            .hosts()
            .entries()
            .iter()
            .find(|entry| entry.machine_id == machine_id)
            .map(|entry| entry.name.clone())
    });
    let local_refusal = match owner {
        Some(_) => drain_entry_admission(runtime, DrainEntryPoint::OwnerDrain, &[])?
            .into_result()
            .err()
            .map(|error| error.to_string()),
        None => None,
    };
    let crews = runtime
        .base()
        .configured_crew_registry_projection()
        .crews
        .into_iter()
        .map(|crew| json!({"name": crew.name, "enabled": crew.enabled}))
        .collect::<Vec<_>>();
    let complexity_pools =
        crew_pool::workspace_complexity_crew_pools(runtime).unwrap_or_else(|error| {
            tracing::warn!(
                %error,
                "workspace complexity pools unreadable; the composer shows none"
            );
            Value::Null
        });
    let policy = runtime.base().operation_policy();
    let review = if policy.review_before_pr.value {
        json!({"timing": "before-pr", "source": policy.review_before_pr.source.label()})
    } else if policy.review_before_landing.value {
        json!({"timing": "before-landing", "source": policy.review_before_landing.source.label()})
    } else {
        json!({"timing": "none", "source": policy.review_before_landing.source.label()})
    };
    Ok(json!({
        "checkout": if owner.is_some() { "replica" } else { "owner" },
        "workspace_id": workspace_id,
        "this_host": hosts.and_then(|hosts| hosts.local()).map(|local| local.name.clone()),
        "owner_machine_id": owner,
        "owner_host": owner_host,
        "pull_selector": owner
            .as_deref()
            .zip(workspace_id.as_deref())
            .map(|(machine, workspace)| format!("{machine}/{workspace}")),
        "local_refusal": local_refusal,
        "pull_refusal": distributed::pull_drain_checkout_refusal(runtime.base())
            .map(|error| error.to_string()),
        "crews": crews,
        "complexity_pools": complexity_pools,
        "review": review,
    }))
}
