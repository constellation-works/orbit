use super::task::{enter_isolated_child, test_runtime};
use crate::app::task::{self, TaskAddParams};

#[test]
fn summary_rows_resolve_explicit_effort_crew() {
    if !enter_isolated_child(module_path!(), "summary_rows_resolve_explicit_effort_crew") {
        return;
    }
    let (_root, runtime) = test_runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Crew projection".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut row = task::get_task_row(runtime.stored(), &task.id).unwrap();
    row.task.crew = Some("orchestration@high".into());
    let core = crate::composition::core_for_command(runtime.clone());
    let rows = task::exec(
        &core,
        task::Command::Read(task::Read::Rows(Box::new(task::RowsRead {
            rows: vec![row],
            riskiness: None,
        }))),
    )
    .unwrap()
    .into_rows()
    .unwrap();
    assert_eq!(rows[0]["resolved_crew"], "orchestration@high");
    assert_eq!(rows[0]["crew_model"], "orchestration-model");
}
