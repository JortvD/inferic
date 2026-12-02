use super::{Store, now};
use anyhow::Result;
use inferic_protocol::{SESSION_CACHE_SLOTS, SessionSnapshot};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

impl Store {
    pub(crate) fn save_session_snapshots(&self, snapshots: &[SessionSnapshot]) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "DELETE FROM session_checkpoints WHERE expires<=?",
            [now() as i64],
        )?;
        for snapshot in snapshots {
            tx.execute(
                "INSERT INTO session_checkpoints VALUES (?,?,?,?,?,?)
                 ON CONFLICT(session) DO UPDATE SET id=excluded.id,worker=excluded.worker,
                    compatibility=excluded.compatibility,expires=excluded.expires,manifest=excluded.manifest
                 WHERE excluded.expires >= session_checkpoints.expires",
                params![snapshot.session, snapshot.id.to_string(), snapshot.gpu.worker.to_string(),
                    snapshot.compatibility, snapshot.expires as i64, serde_json::to_string(snapshot)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn session_snapshots(
        &self,
        session: Option<&str>,
        destination: Uuid,
        compatibility: &str,
    ) -> Result<Vec<SessionSnapshot>> {
        let db = self.0.lock().unwrap();
        db.execute(
            "DELETE FROM session_checkpoints WHERE expires<=?",
            [now() as i64],
        )?;
        let mut stmt = db.prepare(
            "SELECT manifest FROM session_checkpoints WHERE worker<>?1
             AND (?2 IS NULL OR session=?2) AND compatibility=?3 ORDER BY expires DESC, rowid DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                destination.to_string(),
                session,
                compatibility,
                SESSION_CACHE_SLOTS as i64
            ],
            |row| row.get::<_, String>(0),
        )?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    pub(crate) fn session_snapshot_source(&self, snapshot: Uuid) -> Result<Option<Uuid>> {
        let db = self.0.lock().unwrap();
        let value: Option<String> = db
            .query_row(
                "SELECT worker FROM session_checkpoints WHERE id=? AND expires>?",
                params![snapshot.to_string(), now() as i64],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.map(|worker| Uuid::parse_str(&worker)).transpose()?)
    }
}
