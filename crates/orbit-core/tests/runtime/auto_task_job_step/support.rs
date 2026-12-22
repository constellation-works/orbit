use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::runtime::Run;
use orbit_types::task::{TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::{AutoTaskSchedule, AutoTaskTemplate, DedupePolicy};

pub(super) fn runtime_with_job(name: &str, yaml: &str) -> Run {
    let runtime = orbit_core::composition::in_memory().unwrap();
    let jobs_dir = runtime.base().paths().jobs_dir.clone();
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(jobs_dir.join(format!("{name}.yaml")), yaml).unwrap();
    runtime
}

pub(super) fn add_auto_task(runtime: &Run, name: &str) {
    orbit_core::app::auto_task::auto_task_add(
        runtime,
        AutoTaskAddParams {
            name: name.into(),
            description: "Full QA sweep".into(),
            schedule: AutoTaskSchedule::every_minutes(60),
            template: AutoTaskTemplate {
                title: "Full QA sweep".into(),
                description: "Sweep".into(),
                acceptance_criteria: vec!["Report findings".into()],
                task_type: TaskType::Chore,
                tags: Vec::new(),
                required_tools: Vec::new(),
                context_files: Vec::new(),
                priority: TaskPriority::Medium,
                complexity: None,
                crew: None,
                status: TaskStatus::Backlog,
            },
            dedupe: DedupePolicy::SkipIfOpen,
        },
    )
    .unwrap();
}
