//! Already-landed fixtures whose test path contains `commit::already`.

pub mod already {
    #[test]
    fn absorbed_baseline_repairs() {
        use crate::commit_verifier::absorbed_scope as scope;

        crate::git_fixture::isolated(module_path!(), "absorbed_baseline_repairs", || {
            crate::git_fixture::run_scenarios(&[
                (
                    "empty scope repair lands and records its file",
                    scope::absorbed_empty_scope_repair_lands_and_records_its_file,
                ),
                (
                    "absorbed candidate with rejected validation leaves scope unchanged",
                    scope::absorbed_candidate_with_rejected_validation_leaves_scope_unchanged,
                ),
                (
                    "declared matching scope is not widened again",
                    scope::declared_matching_scope_is_not_widened_again,
                ),
                (
                    "empty scope without own candidate stays refused",
                    scope::empty_scope_without_own_candidate_stays_refused,
                ),
                (
                    "non-ancestor covering stays refused",
                    scope::non_ancestor_covering_stays_refused,
                ),
                (
                    "unmarked covering stays refused",
                    scope::unmarked_covering_stays_refused,
                ),
                (
                    "anchored path edited after landing stays refused",
                    scope::anchored_path_edited_after_landing_stays_refused,
                ),
                (
                    "differing candidate content is not absorbed",
                    scope::differing_candidate_content_is_not_absorbed,
                ),
                (
                    "irregular candidate paths stay refused",
                    scope::irregular_candidate_paths_stay_refused,
                ),
                (
                    "stale resume is not absorbed",
                    scope::stale_resume_is_not_absorbed,
                ),
                (
                    "mixed declared scope is not extended",
                    scope::mixed_declared_scope_is_not_extended,
                ),
                (
                    "absorbed regular-file deletion lands and records its file",
                    scope::absorbed_regular_file_deletion_lands_and_records_its_file,
                ),
                (
                    "absorbed deletion matching rename status is recorded",
                    scope::absorbed_deletion_matching_rename_status_is_recorded,
                ),
                (
                    "covering rename of absent anchor stays refused",
                    scope::covering_rename_of_absent_anchor_stays_refused,
                ),
                (
                    "covering inexact rename past the limit stays refused",
                    scope::covering_inexact_rename_past_limit_stays_refused,
                ),
                (
                    "deleted irregular anchors stay refused",
                    scope::deleted_irregular_anchors_stay_refused,
                ),
                (
                    "absent anchor without deletion evidence stays refused",
                    scope::absent_anchor_without_deletion_evidence_stays_refused,
                ),
                (
                    "deleted anchor outside workspace stays refused",
                    scope::deleted_anchor_outside_workspace_stays_refused,
                ),
                (
                    "absent anchor of a parentless covering commit stays refused",
                    scope::parentless_covering_absent_anchor_stays_refused,
                ),
            ]);
        });
    }
}
