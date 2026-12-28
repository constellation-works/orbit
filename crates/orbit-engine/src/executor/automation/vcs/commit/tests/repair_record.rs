use crate::executor::automation::vcs::commit::repair_record::{RepairCommit, with_repair_entries};

fn repair(sha: &str, at: &str, path: &str) -> RepairCommit {
    RepairCommit {
        sha: sha.to_string(),
        at: at.to_string(),
        run_id: "jrun-1".to_string(),
        step_id: "complete_pr".to_string(),
        task_ids: vec!["ORB-9".to_string()],
        paths: vec![path.to_string()],
    }
}

/// A later repair rereads the whole candidate, whose earlier repair commit a
/// rebase may have rewritten; only the new repair may add an entry.
#[test]
fn each_repair_is_recorded_once_even_after_a_rebase() {
    let original = "## Summary\n\nAdded the guard.\n";
    let first = repair("aaa", "2026-12-22T01:20:33+00:00", "a.rs");
    let one = with_repair_entries(original, "ORB-9", std::slice::from_ref(&first)).unwrap();
    assert!(one.starts_with(original));

    let rebased = repair("ccc", &first.at, "a.rs");
    let second = repair("bbb", "2026-12-22T02:00:00+00:00", "b.rs");
    let repairs = [rebased, second];
    let two = with_repair_entries(&one, "ORB-9", &repairs).unwrap();
    assert!(two.starts_with(&one));
    assert_eq!(two.matches("## Repair 2026-12-22").count(), 2);
    assert!(two.contains("`aaa`") && two.contains("`bbb`") && !two.contains("`ccc`"));

    assert_eq!(with_repair_entries(&two, "ORB-9", &repairs), None);
    assert_eq!(with_repair_entries(original, "ORB-8", &repairs), None);
}
