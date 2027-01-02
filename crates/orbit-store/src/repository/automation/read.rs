//! Reads available to snapshots and write transactions.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::workflow::automation::recovery::RecoveryRecord;
use orbit_types::workflow::automation::{AcceptedCoverage, AutomationState, BatchWaiver, Delivery};
use rusqlite::{OptionalExtension, params};

use super::codec::decode;
use super::{AutomationRepository, checkpoint, record_id};

impl<Access> AutomationRepository<'_, Access> {
    pub fn receipt(
        &self,
        consumer: &str,
        batch: &str,
    ) -> Result<Option<AcceptedCoverage>, OrbitError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT receipt_json FROM automation_coverage WHERE consumer=?1 AND batch_id=?2",
                params![consumer, batch],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        raw.as_deref().map(decode).transpose()
    }

    pub fn receipt_count(&self, consumer: &str) -> Result<usize, OrbitError> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM automation_coverage WHERE consumer=?1",
                [consumer],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)?;
        usize::try_from(count)
            .map_err(|_| OrbitError::Store("invalid accepted coverage count".into()))
    }

    pub fn state(&self, consumer: &str) -> Result<Option<AutomationState>, OrbitError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT state_json FROM automation_consumers WHERE consumer=?1",
                [consumer],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        raw.as_deref().map(decode).transpose()
    }

    pub fn states_page(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AutomationState>, OrbitError> {
        checkpoint::states_page(
            self.conn,
            checkpoint::StateTable::Automation,
            prefix,
            after,
            limit,
            |consumer, raw| {
                let state: AutomationState = decode(raw)?;
                if state.consumer != consumer {
                    return Err(OrbitError::Store(
                        "persisted automation consumer key does not match its state".into(),
                    ));
                }
                Ok(state)
            },
        )
    }

    pub fn receipts(
        &self,
        consumer: &str,
        limit: usize,
    ) -> Result<Vec<AcceptedCoverage>, OrbitError> {
        let mut stmt = self.conn
                .prepare(
                    "SELECT receipt_json FROM automation_coverage WHERE consumer=?1 ORDER BY accepted_at DESC,batch_id DESC LIMIT ?2",
                )
                .map_err(sqlite_store_error)?;

        let rows = stmt
            .query_map(params![consumer, limit.min(100)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sqlite_store_error)?;

        rows.map(|row| decode(&row.map_err(sqlite_store_error)?))
            .collect()
    }

    pub fn waivers(&self, consumer: &str, limit: usize) -> Result<Vec<BatchWaiver>, OrbitError> {
        let mut stmt = self.conn
            .prepare(
                "SELECT waiver_json FROM automation_waivers WHERE consumer=?1 ORDER BY rowid DESC LIMIT ?2",
            )
            .map_err(sqlite_store_error)?;

        let rows = stmt
            .query_map(params![consumer, limit.min(100)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sqlite_store_error)?;

        rows.map(|row| decode(&row.map_err(sqlite_store_error)?))
            .collect()
    }

    pub fn waiver(&self, consumer: &str, batch: &str) -> Result<Option<BatchWaiver>, OrbitError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT waiver_json FROM automation_waivers WHERE consumer=?1 AND batch_id=?2",
                params![consumer, batch],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        raw.as_deref().map(decode).transpose()
    }

    pub fn recoveries(
        &self,
        consumer: &str,
        limit: usize,
    ) -> Result<Vec<RecoveryRecord>, OrbitError> {
        let mut stmt = self.conn
            .prepare(
                "SELECT record_json FROM automation_recoveries WHERE consumer=?1 ORDER BY recorded_at DESC,rowid DESC LIMIT ?2",
            )
            .map_err(sqlite_store_error)?;

        let rows = stmt
            .query_map(params![consumer, limit.min(100)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sqlite_store_error)?;

        rows.map(|row| decode(&row.map_err(sqlite_store_error)?))
            .collect()
    }

    pub fn delivery_intents(
        &self,
        repository: &str,
        branch: &str,
        commits: &[String],
    ) -> Result<Vec<Delivery>, OrbitError> {
        self.delivery_intents_page(repository, branch, commits)
            .map(|(deliveries, _, _)| deliveries)
    }

    /// Return one bounded page, the number of commits scanned, and whether a
    /// single commit had more intents than fit in the page.
    pub fn delivery_intents_page(
        &self,
        repository: &str,
        branch: &str,
        commits: &[String],
    ) -> Result<(Vec<Delivery>, usize, bool), OrbitError> {
        if commits.len() > 200 {
            return Err(OrbitError::InvalidInput(
                "delivery lookup exceeds page limit".into(),
            ));
        }
        // One observation page. Scan `commits` in caller order and stop before
        // a commit whose unseen intents would overflow the page, so sibling
        // intents on the same commit are never split across pages. When `found`
        // is empty, admit up to `PAGE` intents from the first commit so a
        // single commit with overlapping intents stays bounded and still
        // surfaces ambiguity. A delivery spanning several requested commits is
        // returned once, keyed by record id.
        const PAGE: usize = 50;
        const FETCH_LIMIT: usize = PAGE + 1;
        let mut found = std::collections::BTreeMap::new();
        let query = format!(
            "SELECT i.record_id,i.delivery_json FROM automation_delivery_members m \
             JOIN automation_delivery_intents i ON i.record_id=m.record_id \
             WHERE m.repository=?1 AND m.branch=?2 AND m.commit_id=?3 \
             ORDER BY i.record_id LIMIT {FETCH_LIMIT}"
        );
        let mut stmt = self.conn.prepare(&query).map_err(sqlite_store_error)?;

        let mut scanned = 0;
        let mut truncated = false;
        for sha in commits {
            if found.len() >= PAGE {
                break;
            }
            let rows = stmt
                .query_map(params![repository, branch, sha], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(sqlite_store_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_store_error)?;

            let new_count = rows
                .iter()
                .filter(|(id, _)| !found.contains_key(id))
                .count();
            if found.len() + new_count > PAGE && !found.is_empty() {
                break;
            }
            if found.is_empty() && new_count > PAGE {
                truncated = true;
            }
            for (id, raw) in rows {
                if found.contains_key(&id) {
                    continue;
                }
                if found.len() >= PAGE {
                    break;
                }
                found.insert(id, decode(&raw)?);
            }
            scanned += 1;
        }

        Ok((found.into_values().collect(), scanned, truncated))
    }

    pub fn delivery_intent(&self, delivery: &Delivery) -> Result<Option<Delivery>, OrbitError> {
        let id = record_id(delivery);
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT delivery_json FROM automation_delivery_intents WHERE record_id=?1",
                [&id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        raw.as_deref().map(decode).transpose()
    }
}
