// Verify the status-filtered friction list query uses the composite status/created_at
// index without scanning the table or building a temporary B-tree.

#[test]
fn friction_list_query_plan_uses_status_created_index_without_temp_btree() {
    let store = Store::open_in_memory().unwrap();
    let conn = store.connection();
    let conn = conn.lock().unwrap();

    for status in ["open", "triaged"] {
        for direction in ["ASC", "DESC"] {
            let sql = format!(
                "EXPLAIN QUERY PLAN
                 SELECT friction_id, title, model, status, created_at, resolved_at,
                        during_task, resolved_by_task, tags_json, body, legacy_path, rehome_to
                 FROM friction_records r
                 WHERE r.workspace_id = ?1 AND r.status IN (?2)
                 ORDER BY r.created_at {direction}, r.friction_id {direction}
                 LIMIT ?3 OFFSET ?4"
            );
            let mut stmt = conn.prepare(&sql).unwrap();
            let details: Vec<String> = stmt
                .query_map(rusqlite::params!["ws_orbit", status, 100i64, 0i64], |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let joined = details.join(" | ");
            assert!(
                joined.contains("idx_friction_records_status_created"),
                "status={status} {direction} must use idx_friction_records_status_created: {joined}"
            );
            assert!(
                !joined.contains("SCAN "),
                "status={status} {direction} must not table-scan friction_records: {joined}"
            );
            assert!(
                !joined.contains("TEMP B-TREE"),
                "status={status} {direction} must not sort via a temp B-tree: {joined}"
            );
        }
    }
}
