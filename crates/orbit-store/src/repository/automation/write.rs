//! Writes available only inside a write transaction.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::workflow::automation::recovery::RecoveryRecord;
use orbit_types::workflow::automation::{
    AcceptedCoverage, AutomationState, BatchAttempt, BatchWaiver, Delivery,
};
use rusqlite::params;

use super::codec::encode;
use super::{AutomationRepository, checkpoint, intent_id, record_id};
use crate::store::Tx;

impl AutomationRepository<'_, Tx<'_>> {
    pub fn insert_state(&self, state: &AutomationState) -> Result<bool, OrbitError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO automation_consumers VALUES (?1,0,?2)",
                params![state.consumer, encode(state)?],
            )
            .map(|n| n == 1)
            .map_err(sqlite_store_error)
    }

    /// Replace a checkpoint only if the decoded prior row still matches.
    pub fn replace_state(
        &self,
        previous: &AutomationState,
        next: &AutomationState,
    ) -> Result<bool, OrbitError> {
        checkpoint::advance(self.conn, previous, next)
    }

    /// Delete a checkpoint only if the decoded prior row still matches.
    pub fn delete_state(&self, previous: &AutomationState) -> Result<bool, OrbitError> {
        let Some(raw) = checkpoint::previous_json(self.conn, previous)? else {
            return Ok(false);
        };
        self.conn.execute(
            "DELETE FROM automation_consumers WHERE consumer=?1 AND generation=?2 AND state_json=?3",
            params![previous.consumer, previous.generation, raw],
        ).map(|changed| changed != 0).map_err(sqlite_store_error)
    }

    pub fn insert_receipt(
        &self,
        previous: &AutomationState,
        receipt: &AcceptedCoverage,
    ) -> Result<(), OrbitError> {
        let conn = self.conn;
        // Preserve shipped delivery receipt bytes; member records carry
        // only their frozen action, never the unrelated consumer inventory.
        let batch_json = if let Some(members) = &previous.members {
            encode(&serde_json::json!({"state_member": members.active}))?
        } else {
            encode(&previous.active)?
        };

        conn.execute(
            "INSERT INTO automation_coverage VALUES (?1,?2,?3,?4,?5)",
            params![
                receipt.batch_id,
                previous.consumer,
                batch_json,
                encode(receipt)?,
                receipt.accepted_at.to_rfc3339()
            ],
        )
        .map_err(sqlite_store_error)?;
        Ok(())
    }

    pub fn insert_waiver(
        &self,
        consumer: &str,
        active: &BatchAttempt,
        waiver: &BatchWaiver,
    ) -> Result<(), OrbitError> {
        let conn = self.conn;
        conn.execute(
            "INSERT INTO automation_waivers VALUES (?1,?2,?3,?4)",
            params![waiver.batch_id, consumer, encode(active)?, encode(waiver)?],
        )
        .map_err(sqlite_store_error)?;

        Ok(())
    }

    pub fn insert_recovery(
        &self,
        consumer: &str,
        record: &RecoveryRecord,
    ) -> Result<(), OrbitError> {
        let conn = self.conn;

        let record_json = encode(record)?;
        let record_id = sha256_hex(record_json.as_bytes());

        conn.execute(
            "INSERT INTO automation_recoveries VALUES (?1,?2,?3,?4)",
            params![record_id, consumer, record.at.to_rfc3339(), record_json],
        )
        .map_err(sqlite_store_error)?;

        Ok(())
    }

    pub fn insert_delivery_intent(&self, delivery: &Delivery) -> Result<(), OrbitError> {
        let conn = self.conn;
        let id = record_id(delivery);
        conn.execute(
            "INSERT INTO automation_delivery_intents VALUES (?1,?2,?3,?4)",
            params![id, delivery.repository, delivery.branch, encode(delivery)?],
        )
        .map_err(sqlite_store_error)?;

        for sha in &delivery.commits {
            conn.execute(
                "INSERT INTO automation_delivery_members VALUES (?1,?2,?3,?4)",
                params![delivery.repository, delivery.branch, sha, id],
            )
            .map_err(sqlite_store_error)?;
        }

        Ok(())
    }

    /// Remove the intent retained under `key` for the landing of `after`.
    pub fn delete_delivery_intent(&self, key: &str, after: &str) -> Result<(), OrbitError> {
        let id = intent_id(key, after);
        for table in ["automation_delivery_members", "automation_delivery_intents"] {
            self.conn
                .execute(&format!("DELETE FROM {table} WHERE record_id=?1"), [&id])
                .map_err(sqlite_store_error)?;
        }
        Ok(())
    }
}
