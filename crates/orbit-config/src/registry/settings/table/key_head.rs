// Assembles the settings table in the parent module. Edition 2024 resolves
// identifiers in a nested `macro_rules` body at the outermost call site, so
// `table` invokes this macro beside `define_config_settings!`.
macro_rules! assemble_config_settings {
    () => {
        with_tail_keys! {
    codex_approval_policy: Option<String> => String {
        key: "execution.codex.approval_policy", value_type: "string",
        description: "Codex approval policy.",
        section: ConfigSection::Execution, order: 20,
        tier: ConfigKeyTier::Advanced,
        allowed: one_of(CODEX_APPROVAL_POLICIES),
        resolve: |raw: Option<String>| resolve_optional_choice(raw, "execution.codex.approval_policy"),
    },
    codex_sandbox: String => String {
        key: "execution.codex.sandbox", value_type: "string",
        description: "Codex sandbox mode.",
        section: ConfigSection::Execution, order: 10,
        allowed: one_of(CODEX_PROVIDER_SANDBOX_MODES),
        resolve: |raw: Option<String>| resolve_choice(raw, "workspace-write", "execution.codex.sandbox"),
    },
    execution_env_pass: Vec<String> => Vec<String> {
        key: "execution.env.pass", value_type: "array<string>",
        description: "Environment variable names passed through into agent subprocesses.",
        section: ConfigSection::Execution, order: 30,
        allowed: format("environment variable names"),
        resolve: |raw: Option<Vec<String>>| raw.map(normalize_pass_list).unwrap_or_else(|| Ok(default_pass_list())),
    },
    execution_env_login_auth: Vec<String> => Vec<String> {
        key: "execution.env.login_auth", value_type: "array<string>",
        description: "Providers whose agents authenticate through the CLI's own login, so their credential variables in execution.env.pass are not reported when unset.",
        section: ConfigSection::Execution, order: 31,
        tier: ConfigKeyTier::Advanced,
        allowed: each_of(&["claude", "codex"]),
        resolve: |raw: Option<Vec<String>>| normalize_login_auth(raw.unwrap_or_default()),
    },
    machine_github_quota_agent_reserve_percent: u8 => u8 {
        key: "machine.github_quota.agent_reserve_percent", value_type: "integer",
        description: "Share of the host's GitHub API quota per resource that agent `github.*` reads may not spend; 0 disables their refusal.",
        section: ConfigSection::Machine, order: 37,
        allowed: integers(0, 100, "%"),
        resolve: |raw: Option<u8>| resolve_bounded_range(raw, 20, "machine.github_quota.agent_reserve_percent"),
    },
    machine_github_quota_background_reserve_percent: u8 => u8 {
        key: "machine.github_quota.background_reserve_percent", value_type: "integer",
        description: "Share of the host's GitHub API quota per resource that background reads (sweeps, sources) may not spend; 0 disables their refusal.",
        section: ConfigSection::Machine, order: 38,
        allowed: integers(0, 100, "%"),
        resolve: |raw: Option<u8>| resolve_bounded_range(raw, 10, "machine.github_quota.background_reserve_percent"),
    },
    machine_github_quota_delivery_reserve_percent: u8 => u8 {
        key: "machine.github_quota.delivery_reserve_percent", value_type: "integer",
        description: "Share of the host's GitHub API core quota reserved for delivery \
                      mutations; agent and background reads with a zero class reserve may spend \
                      it, and the exhaustion hold still refuses all callers.",
        section: ConfigSection::Machine, order: 39,
        allowed: integers(0, 100, "%"),
        resolve: |raw: Option<u8>|
            resolve_bounded_range(raw, 2, "machine.github_quota.delivery_reserve_percent"),
    },
    machine_github_quota_refresh_interval_seconds: u32 => u32 {
        key: "machine.github_quota.refresh_interval_seconds", value_type: "integer",
        description: "Shortest interval between two reads of GitHub's rate-limit endpoint on this host.",
        section: ConfigSection::Machine, order: 39,
        tier: ConfigKeyTier::Advanced,
        allowed: integers(10, 3600, "seconds"),
        resolve: |raw: Option<u32>| resolve_bounded_range(raw, 60, "machine.github_quota.refresh_interval_seconds"),
    },
    machine_id: Option<String> => String {
        key: "machine.id", value_type: "string",
        description: "Stable generated identity of this machine, written once by orbit init.",
        section: ConfigSection::Machine, order: 10,
        resolve: |raw: Option<String>| resolve_machine_id(raw),
    },
    machine_auto_concurrency_admit_cpu_percent: u8 => u8 {
        key: "machine.auto_concurrency.admit_cpu_percent", value_type: "integer",
        description: "Maximum forecast CPU utilization as a percentage of host cores.",
        section: ConfigSection::Machine, order: 33,
        allowed: PERCENT,
        resolve: |raw: Option<u8>| resolve_bounded_range(raw, 90, "machine.auto_concurrency.admit_cpu_percent"),
    },
    machine_auto_concurrency_min_profile_deliveries: u32 => u32 {
        key: "machine.auto_concurrency.min_profile_deliveries", value_type: "integer",
        description: "Minimum completed deliveries before a profile is used without fallback.",
        section: ConfigSection::Machine, order: 36,
        resolve: |raw: Option<u32>| Ok::<_, OrbitError>(raw.unwrap_or(10)),
    },
    machine_auto_concurrency_mode: orbit_types::workflow::AutoConcurrencyMode => String {
        key: "machine.auto_concurrency.mode", value_type: "string",
        description: "Forecast admission mode.",
        section: ConfigSection::Machine, order: 32,
        allowed: one_of(&["off", "shadow", "enforce"]),
        resolve: |raw: Option<String>| {
            resolve_choice(raw, "off", "machine.auto_concurrency.mode")?.parse()
                .map_err(|error| {
                    OrbitError::InvalidInput(format!("machine.auto_concurrency.mode: {error}"))
                })
        },
    },
    machine_labels: Vec<String> => Vec<String> {
        key: "machine.labels", value_type: "array<string>",
        description: "Capability labels this machine carries for tasks that require them; its OS is an implicit label.",
        section: ConfigSection::Machine, order: 25,
        resolve: |raw: Option<Vec<String>>| resolve_machine_labels(raw),
    },
    machine_name: Option<String> => String {
        key: "machine.name", value_type: "string",
        description: "Operator-chosen display name for this machine.",
        section: ConfigSection::Machine, order: 20,
        resolve: |raw: Option<String>| resolve_machine_name(raw),
    },
    machine_task_prefix: Option<String> => String {
        key: "machine.task_prefix", value_type: "string",
        description: "Task-id namespace for ids minted on this machine, chosen once and not settable.",
        section: ConfigSection::Machine, order: 30,
        resolve: |raw: Option<String>| resolve_task_prefix(raw),
    },
    machine_worker_containment: crate::WorkerContainmentMode => String {
        key: "machine.worker_containment", value_type: "string",
        description: "How detached pipeline workers are bounded.",
        section: ConfigSection::Machine, order: 40,
        allowed: one_of(crate::alias::WorkerContainmentMode::CHOICES),
        resolve: |raw: Option<String>| {
            let value = resolve_choice(raw, "warn", crate::alias::WORKER_CONTAINMENT_KEY)?;
            crate::alias::WorkerContainmentMode::parse(&value)
        },
    },
    machine_worker_memory_high: MemoryLimit => String {
        key: "machine.worker_memory_high", value_type: "string",
        description: "MemoryHigh for each contained worker scope, where throttling starts.",
        section: ConfigSection::Machine, order: 50,
        tier: ConfigKeyTier::Advanced,
        allowed: format("bytes with an optional K, M, G or T suffix, a percentage of RAM, or infinity"),
        resolve: |raw: Option<String>| resolve_memory_limit(raw, DEFAULT_WORKER_MEMORY_HIGH, "machine.worker_memory_high"),
    },
    machine_worker_memory_max: MemoryLimit => String {
        key: "machine.worker_memory_max", value_type: "string",
        description: "MemoryMax for each contained worker scope, where the kernel may OOM-kill.",
        section: ConfigSection::Machine, order: 60,
        tier: ConfigKeyTier::Advanced,
        allowed: format("bytes with an optional K, M, G or T suffix, a percentage of RAM, or infinity"),
        resolve: |raw: Option<String>| resolve_memory_limit(raw, DEFAULT_WORKER_MEMORY_MAX, "machine.worker_memory_max"),
    },
    machine_worker_tasks_max: u32 => u32 {
        key: "machine.worker_tasks_max", value_type: "integer",
        description: "TasksMax for each contained worker scope, capping processes and threads.",
        section: ConfigSection::Machine, order: 70,
        tier: ConfigKeyTier::Advanced,
        allowed: integers_from(1, "tasks"),
        resolve: |raw: Option<u32>| resolve_worker_tasks_max(raw),
    },
    machine_worker_cpu_quota: u32 => u32 {
        key: "machine.worker_cpu_quota", value_type: "integer",
        description: "CPUQuota for each contained worker scope, as a percentage of one core.",
        section: ConfigSection::Machine, order: 75,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<u32>| Ok::<_, OrbitError>(raw.unwrap_or(0)),
    },
    machine_script_timeout_max_seconds: u64 => u64 {
        key: "machine.script_timeout_max_seconds", value_type: "integer",
        description: "Longest timeout any script runs with on this host, whatever its grant \
            records.",
        section: ConfigSection::Machine, order: 80,
        tier: ConfigKeyTier::Advanced,
        allowed: integers(1, u32::MAX as u64, "seconds"),
        resolve: |raw: Option<u64>| resolve_bounded_range(
            raw,
            ScriptGrantLimits::default().timeout_max_seconds,
            "machine.script_timeout_max_seconds",
        ),
    },
    machine_script_scratch_max_bytes: u64 => u64 {
        key: "machine.script_scratch_max_bytes", value_type: "integer",
        description: "Largest scratch directory any script gets on this host, whatever its grant \
            records.",
        section: ConfigSection::Machine, order: 81,
        tier: ConfigKeyTier::Advanced,
        allowed: integers_from(1, "bytes"),
        resolve: |raw: Option<u64>| resolve_bounded_range(
            raw,
            ScriptGrantLimits::default().scratch_max_bytes,
            "machine.script_scratch_max_bytes",
        ),
    },
    github_auth: String => String {
        key: "github.auth", value_type: "string",
        description: "GitHub authentication for this workspace: gh or app.",
        section: ConfigSection::Delivery, order: 142,
        allowed: one_of(&["gh", "app"]),
        resolve: |raw: Option<String>| resolve_choice(raw, "gh", "github.auth"),
    },
    machine_github_app_client_id: Option<String> => String {
        key: "machine.github.app.client_id", value_type: "string",
        description: "Client identifier of the GitHub App.",
        section: ConfigSection::Machine, order: 90,
        resolve: |raw: Option<String>| {
            resolve_optional_non_empty(raw, "machine.github.app.client_id")
        },
    },
    machine_github_app_installation_id: Option<u64> => u64 {
        key: "machine.github.app.installation_id", value_type: "integer",
        description: "Positive GitHub App installation identifier.",
        section: ConfigSection::Machine, order: 91,
        allowed: integers_from(1, "installation id"),
        resolve: |raw: Option<u64>| if raw == Some(0) {
            Err(OrbitError::InvalidInput(
                "machine.github.app.installation_id must be positive".into()
            ))
        } else { Ok(raw) },
    },
    machine_github_app_private_key: Option<String> => String {
        key: "machine.github.app.private_key", value_type: "string",
        description: "Absolute or ~/ path to the owner-only GitHub App RSA private key file.",
        section: ConfigSection::Machine, order: 92,
        resolve: |raw: Option<String>| {
            let path = resolve_optional_non_empty(raw, "machine.github.app.private_key")?;
            if path.as_ref().is_some_and(|p| {
                (!Path::new(p).is_absolute() && !p.starts_with("~/")) || p.contains(['\r','\n'])
            }) {
                return Err(OrbitError::InvalidInput(
                    "machine.github.app.private_key must be an absolute or ~/ file path".into()
                ));
            }
            Ok(path)
        },
    },
    pr_delivery_authors: Vec<String> => Vec<String> {
        key: "pr.delivery_authors", value_type: "array<string>",
        description: "Forge logins whose pull requests count as Orbit-authored.",
        section: ConfigSection::Delivery, order: 141,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<Vec<String>>| Ok::<_, OrbitError>(normalize_logins(raw.unwrap_or_default())),
    },
    pr_title_template: Option<String> => String {
        key: "pr.title_template", value_type: "string",
        description: "Template for a single-task pull request title; unset uses the task title.",
        section: ConfigSection::Delivery, order: 170,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<String>| resolve_text_template(raw, "pr.title_template"),
    },
    pr_body_template: Option<String> => String {
        key: "pr.body_template", value_type: "string",
        description: "Pull request body template source; unset uses Orbit's layout.",
        section: ConfigSection::Delivery, order: 171,
        tier: ConfigKeyTier::Advanced,
        allowed: format("\"repo\" or a repository-relative path"),
        detail: "A path is read at the delivery base.",
        resolve: |raw: Option<String>| resolve_pr_body_template(raw, "pr.body_template"),
    },
    pr_publish_held_task_text: bool => bool {
        key: "pr.publish_held_task_text", value_type: "bool",
        description: "Publish the full text of a task with an approval hold tag.",
        section: ConfigSection::Delivery, order: 172,
        tier: ConfigKeyTier::Advanced,
        detail: "Description, criteria and review findings; tags: `workflow.approval_hold_tags`.",
        resolve: |raw: Option<bool>| Ok::<_, OrbitError>(raw.unwrap_or(false)),
    },
    pr_agent_sections: Vec<String> => Vec<String> {
        key: "pr.agent_sections", value_type: "array<string>",
        description: "Pull request body headings the implementer may fill through the pr-sections.json task artifact.",
        section: ConfigSection::Delivery, order: 172,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<Vec<String>>| resolve_name_list(raw, "pr.agent_sections"),
    },
    pr_required_sections: Vec<String> => Vec<String> {
        key: "pr.required_sections", value_type: "array<string>",
        description: "Pull request body headings the implementer must fill through the pr-sections.json task artifact.",
        section: ConfigSection::Delivery, order: 173,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<Vec<String>>| resolve_name_list(raw, "pr.required_sections"),
    },
    pr_missing_required_section: MissingSectionPolicy => String {
        key: "pr.missing_required_section", value_type: "string",
        description: "What happens when a required pull request section or field is unfilled.",
        section: ConfigSection::Delivery, order: 174,
        tier: ConfigKeyTier::Advanced,
        allowed: one_of(MissingSectionPolicy::VALUES),
        detail: "draft opens the pull request as a draft; refuse refuses it.",
        resolve: |raw: Option<String>| {
            resolve_choice(raw, "draft", "pr.missing_required_section")
                .map(|value| MissingSectionPolicy::parse(&value).unwrap_or_default())
        },
    },
    pr_required_fields: Vec<String> => Vec<String> {
        key: "pr.required_fields", value_type: "array<string>",
        description: "Line-oriented pull request body field keys (`Key: value`) required before \
            ready publication.",
        section: ConfigSection::Delivery, order: 175,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<Vec<String>>| resolve_required_fields(raw, "pr.required_fields"),
    },
    pr_labels: Vec<String> => Vec<String> {
        key: "pr.labels", value_type: "array<string>",
        description: "Labels applied to each pull request Orbit opens.",
        section: ConfigSection::Delivery, order: 178,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<Vec<String>>| resolve_name_list(raw, "pr.labels"),
    },
    pr_awaiting_approval_label: Option<String> => String {
        key: "pr.awaiting_approval_label", value_type: "string",
        description: "Label kept on a pull request while only a person's approval is missing.",
        section: ConfigSection::Delivery, order: 178,
        tier: ConfigKeyTier::Advanced,
        allowed: format("one label name"),
        detail: "Unset sends no label request. The label is a sign only and approves nothing.",
        resolve: |raw: Option<String>| resolve_label(raw, "pr.awaiting_approval_label"),
    },
    pr_task_tag_labels: Vec<String> => Vec<String> {
        key: "pr.task_tag_labels", value_type: "array<string>",
        description: "Task tags to mirror as pull request labels.",
        section: ConfigSection::Delivery, order: 178,
        tier: ConfigKeyTier::Advanced,
        allowed: format("task tags"),
        detail: "Matched exactly and applied best-effort after creation or reuse.",
        resolve: resolve_task_tag_labels,
    },
    pr_task_type_labels: BTreeMap<String, String> => BTreeMap<String, String> {
        key: "pr.task_type_labels", value_type: "table<string,string>",
        description: "Task type to pull request label mapping, applied best-effort after creation or reuse.",
        section: ConfigSection::Delivery, order: 178,
        tier: ConfigKeyTier::Advanced,
        resolve: resolve_task_type_labels,
    },
    pr_reviewers: Vec<String> => Vec<String> {
        key: "pr.reviewers", value_type: "array<string>",
        description: "Reviewers (logins or org/team) requested on each pull request Orbit opens.",
        section: ConfigSection::Delivery, order: 179,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<Vec<String>>| resolve_name_list(raw, "pr.reviewers"),
    },
    commit_subject_template: Option<String> => String {
        key: "commit.subject_template", value_type: "string",
        description: "Template for single-task commit subjects; must contain [{{task_id}}]. Unset keeps Orbit's subjects.",
        section: ConfigSection::Delivery, order: 181,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<String>| resolve_commit_subject_template(raw, "commit.subject_template"),
    },
    commit_body_template: Option<String> => String {
        key: "commit.body_template", value_type: "string",
        description: "Template for single-task commit bodies, before trailers. Unset keeps Orbit's bodies.",
        section: ConfigSection::Delivery, order: 182,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<String>| resolve_text_template(raw, "commit.body_template"),
    },
    commit_implementer_email: Option<String> => String {
        key: "commit.implementer_email", value_type: "string",
        description: "Git email address for implementer commits and co-author trailers. \
            Unset uses implementer@orbit.invalid.",
        section: ConfigSection::Delivery, order: 183,
        tier: ConfigKeyTier::Advanced,
        allowed: format("a bare email address"),
        resolve: |raw: Option<String>| resolve_commit_email(raw, "commit.implementer_email"),
    },
    commit_reviewer_email: Option<String> => String {
        key: "commit.reviewer_email", value_type: "string",
        description: "Git email address for reviewer repair commits. \
            Unset uses reviewer@orbit.invalid.",
        section: ConfigSection::Delivery, order: 184,
        tier: ConfigKeyTier::Advanced,
        allowed: format("a bare email address"),
        resolve: |raw: Option<String>| resolve_commit_email(raw, "commit.reviewer_email"),
    },
    commit_recovery_email: Option<String> => String {
        key: "commit.recovery_email", value_type: "string",
        description: "Git email address for step-recovery commits. \
            Unset uses recovery@orbit.invalid.",
        section: ConfigSection::Delivery, order: 185,
        tier: ConfigKeyTier::Advanced,
        allowed: format("a bare email address"),
        resolve: |raw: Option<String>| resolve_commit_email(raw, "commit.recovery_email"),
    },
    commit_committer_email: Option<String> => String {
        key: "commit.committer_email", value_type: "string",
        description: "Git email address for Orbit's committer role, including Orbit-authored \
            fallback commits. Unset uses orbit@orbit.invalid.",
        section: ConfigSection::Delivery, order: 186,
        tier: ConfigKeyTier::Advanced,
        allowed: format("a bare email address"),
        resolve: |raw: Option<String>| resolve_commit_email(raw, "commit.committer_email"),
    },
    branch_name_template: Option<String> => String {
        key: "branch.name_template", value_type: "string",
        description: "Template for single-task delivery branch names; must contain {{task_id}} and {{hash}}.",
        section: ConfigSection::Delivery, order: 187,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<String>| resolve_branch_template(raw, "branch.name_template"),
    },
    pr_task_url_template: Option<String> => String {
        key: "pr.task_url_template", value_type: "string",
        description: "URL template used to link a task id in pull-request descriptions.",
        section: ConfigSection::Housekeeping, order: 70,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<String>| Ok::<_, OrbitError>(raw),
    },
    review_timing: operation::ReviewTimingSetting => String {
        key: "review.timing", value_type: "string",
        description: "When a fresh reviewer runs before landing.",
        section: ConfigSection::Review, order: 10,
        allowed: one_of(operation::ReviewTimingSetting::CANONICAL_CHOICES),
        detail: "before_landing is recommended. before_pr is deprecated but still holds PR creation for a reviewer.",
        resolve: |raw: Option<String>|
            operation::ReviewTimingSetting::parse(raw.as_deref().unwrap_or("off")),
    },
    review_before_landing_hosts: Vec<String> => Vec<String> {
        key: "review.before_landing_hosts", value_type: "array<string>",
        description: "Machine ids whose claimed leaves review their open pull request before landing.",
        section: ConfigSection::Review, order: 16,
        allowed: format("machine ids"),
        resolve: |raw: Option<Vec<String>>| operation::before_landing_hosts(raw).map(Option::unwrap_or_default),
    },
    review_minutes: u32 => u32 {
        key: "review.minutes", value_type: "integer",
        description: "Reviewer runtime minutes for one candidate's review before landing.",
        section: ConfigSection::Review, order: 20,
        allowed: integers(1, operation::MAX_REVIEW_MINUTES as u64, "minutes"),
        resolve: |raw: Option<u32>| operation::review_minutes(raw).map(|minutes| minutes.unwrap_or(DEFAULT_REVIEW_MINUTES)),
    },
    completion_hold: Vec<orbit_types::workflow::CompletionHoldRule> => Vec<orbit_types::workflow::CompletionHoldRule> {
        key: "completion.hold", value_type: "array<table>",
        description: "Rules that keep a --complete run's task in review for risky paths or task traits.",
        section: ConfigSection::Review, order: 40,
        allowed: format("ordered tables of paths, complexity_at_least, types, tags and an optional name"),
        detail: "A rule holds when any of its fields matches: paths against the pull request's changed files, complexity_at_least (low, medium, hard, xhard), types (feature, bug, refactor, chore) or tags. It only lowers done to review; it never grants completion.",
        resolve: |raw: Option<Vec<orbit_types::workflow::CompletionHoldRule>>| crate::completion_hold::admit_completion_hold(raw),
    },
    retention_audit_days: u32 => u32 {
        key: "retention.audit_days", value_type: "integer",
        description: "Days orbit gc audit keeps command and run audit rows.",
        section: ConfigSection::Housekeeping, order: 100,
        allowed: integers(1, 36_500, "days"),
        resolve: |raw: Option<u32>| resolve_retention_days(raw, "retention.audit_days", DEFAULT_RETENTION_DAYS),
    },
    retention_runs_days: u32 => u32 {
        key: "retention.runs_days", value_type: "integer",
        description: "Days after a terminal run before orbit gc runs may drop its pipeline state.",
        section: ConfigSection::Housekeeping, order: 110,
        allowed: integers(30, 36_500, "days"),
        detail: "A stored value below the minimum loads as the minimum, with a warning.",
        resolve: |raw: Option<u32>| resolve_retention_days(raw, "retention.runs_days", 30),
    },
    worktree_reclaim: Vec<String> => Vec<String> {
        key: "worktree.reclaim", value_type: "array<string>",
        description: "Relative globs of rebuildable paths reclaimed in terminal run worktrees.",
        section: ConfigSection::Housekeeping, order: 120,
        tier: ConfigKeyTier::Advanced,
        allowed: format("relative path globs"),
        resolve: resolve_reclaim,
    },
    worktree_reclaim_below_free_mib: Option<u64> => u64 {
        key: "worktree.reclaim_below_free_mib", value_type: "integer",
        description: "Free mebibytes under the state directory below which admission reclaims paths.",
        section: ConfigSection::Housekeeping, order: 130,
        tier: ConfigKeyTier::Advanced,
        resolve: |raw: Option<u64>| Ok::<_, OrbitError>(raw),
    },
    review_baseline_commands: Vec<String> => Vec<String> {
        key: "review.baseline_commands", value_type: "array<string>",
        description: "Commands before-PR review may rerun to confirm a failure also fails on the base.",
        section: ConfigSection::Review, order: 30,
        allowed: format("shell commands"),
        resolve: resolve_unlocked_path_validation_commands,
    },
    tasks_id_start: Option<u32> => u32 {
        key: "tasks.id_start", value_type: "integer",
        description: "Floor for this machine's local task-id allocator.",
        section: ConfigSection::Housekeeping, order: 60,
        resolve: |raw: Option<u32>| Ok::<_, OrbitError>(raw),
    },
}
    };
}
