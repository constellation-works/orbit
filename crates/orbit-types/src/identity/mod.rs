//! Stable identity contracts (`OrbitId`, `ActorIdentity`, machine/workspace/agent/human crew identifiers); imports `task` and `workflow` within `orbit-types` only (I/O-free).

mod actor;
mod agent_family;
mod agent_pair;
mod artifact_ids;
mod auto_effort;
mod crew_env;
mod digest;
mod error;
mod human_crew;
mod id;
mod machine;
mod provenance;
mod session;
mod workspace;

pub use actor::{
    ActorIdentity, PROGRAM_ACTOR_PREFIX, UNIDENTIFIED_ACTOR_LABEL, agent_from_model,
    is_automation_actor, is_program_actor, is_unattributed_actor, normalize_attribution_label,
    normalize_optional_attribution_label, parse_program_actor_name, provider_for_agent_family,
};
pub(crate) use actor::{
    HUMAN_ACTOR_PREFIX, NonAgentAliasKind, UNKNOWN_ACTOR_LABEL, model_shorthand_family,
    non_agent_alias, parse_human_actor_name,
};
pub use agent_family::AgentFamily;
pub use agent_pair::{
    AgentModelPair, CREW_EFFORT_SEPARATOR, Crew, CrewAssignment, ReasoningEffort,
    agent_family_from_cli, all_agent_families, crew_reference_base, find_crew,
    infer_agent_family_from_model, normalize_agent_family_for_model,
    require_canonical_agent_family, resolve_crew, retired_builtin_crew_message,
    retired_builtin_crew_replacement, same_crew_family, validate_antigravity_model,
};
pub use artifact_ids::{is_valid_adr_id, is_valid_friction_id, validate_friction_id};
pub use auto_effort::{
    AUTO_EFFORT, AutoEffortBasis, AutoEffortChoice, AutoEffortSignal, auto_effort_base,
    auto_effort_reference,
};
pub use crew_env::{CrewEnvSource, CrewEnvVar, is_env_var_name};
pub use digest::{is_lower_sha256_hex, is_sha256_hex, lower_hex, sha256_hex};
pub use error::{IdentityError, ProviderModelError};
pub use human_crew::{
    AGENT_CREW_KIND, HUMAN_CREW_KIND, HumanCrew, find_human_crew, human_crew_refusal,
};
pub use id::OrbitId;
pub use machine::{
    AcknowledgedHost, HostOffline, LEGACY_TASK_PREFIX, MACHINE_ID_PREFIX,
    REGISTRY_IDENTIFIER_MAX_BYTES, validate_machine_id, validate_machine_name,
    validate_new_task_prefix, validate_registry_identifier, validate_stored_task_prefix,
};
pub use provenance::{RecordActor, RecordActorKind};
pub use session::{
    is_named_session, is_redacted_session, is_same_caller, is_same_session, is_session_id_digest,
    session_id_digest,
};
pub use workspace::{
    WORKSPACE_ID_PREFIX, canonicalize_workspace_id, validate_workspace_id,
    validate_workspace_partition_id,
};
