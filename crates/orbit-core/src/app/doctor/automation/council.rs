//! Check whether every configured council member can be seated.

use orbit_types::identity::resolve_crew;

use crate::app::doctor::*;
use crate::app::task::host_council_settings;
use crate::runtime::Run;
use crate::unit::executor::can_inspect;

pub(in crate::app::doctor) fn doctor_check_council(runtime: &Run) -> WorkspaceDoctorResult {
    const CHECK: &str = "council";
    let council = match host_council_settings(runtime.base()) {
        Ok(council) => council,
        Err(error) => {
            return actionable_check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot read decision.council: {error}"),
                "Fix the global configuration, then rerun `orbit doctor`.".to_string(),
            );
        }
    };
    if council.crews.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "No act council configured.".to_string(),
        );
    }
    let crews = runtime.host().admission_crew_settings();
    let mut problems = Vec::new();
    for name in &council.crews {
        let crew = match resolve_crew(name, &crews.crews) {
            Ok(crew) => crew,
            Err(error) => {
                problems.push(format!("crew `{name}` cannot be dispatched: {error}"));
                continue;
            }
        };
        let provider = &crew.assignment.provider;
        if !crew.enabled {
            problems.push(format!(
                "{} (provider `{provider}`)",
                orbit_config::disabled_crew_message(crew.base_name())
            ));
            continue;
        }
        match can_inspect(runtime.stored(), &crew) {
            Ok(true) => {}
            Ok(false) => problems.push(format!(
                "crew `{name}` (provider `{provider}`) cannot inspect the source: its provider \
                 has no CLI runtime or its executor declares no `inspection_args`"
            )),
            Err(error) => problems.push(format!(
                "crew `{name}` (provider `{provider}`) could not be checked for inspection: {error}"
            )),
        }
    }
    if problems.is_empty() {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "Every act council crew can inspect the source.".to_string(),
        );
    }
    actionable_check(
        CHECK,
        WorkspaceDoctorStatus::Warning,
        format!(
            "Each member is checked as if it must sit; the raiser may sit out. {}",
            problems.join("; ")
        ),
        "Choose another crew, or add `inspection_args` to the executor once the provider \
         supports inspection; enable disabled crews or correct the named configuration errors. \
         Then rerun `orbit doctor`."
            .to_string(),
    )
}
