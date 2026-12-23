//! What has to survive: the records of the engine, in their order, and a few settings of the mirror.

use ottili_files_sync::{LocalId, Record, State};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub struct Store { db: Connection, records: usize }

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Did this fail only because the disk has no room?
pub fn out_of_room(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    if let Some(rusqlite::Error::SqliteFailure(failure, _)) = error.downcast_ref() { return failure.code == rusqlite::ErrorCode::DiskFull; }
    error.downcast_ref::<std::io::Error>().is_some_and(|e| crate::disk::failure(e) == ottili_files_sync::Failure::Full)
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        // What the engine was told to remember is remembered even if the power goes.
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS records (seq INTEGER PRIMARY KEY, data TEXT NOT NULL);
                          CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v TEXT NOT NULL);")?;
        let records = db.query_row("SELECT count(*) FROM records", [], |r| r.get::<_, i64>(0))? as usize;
        Ok(Store { db, records })
    }

    pub fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT v FROM kv WHERE k = ?1", params![key], |r| r.get(0)).optional()?)
    }
    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO kv (k, v) VALUES (?1, ?2)", params![key, value])?;
        Ok(())
    }

    pub fn load(&self, root: LocalId) -> Result<State> {
        let mut state = State::new(root);
        let mut all = self.db.prepare("SELECT data FROM records ORDER BY seq")?;
        for row in all.query_map([], |r| r.get::<_, String>(0))? { state.apply(serde_json::from_str::<Record>(&row?)?); }
        Ok(state)
    }

    pub fn save(&mut self, records: &[Record]) -> Result<()> {
        let tx = self.db.transaction()?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO records (data) VALUES (?1)")?;
            for record in records { insert.execute(params![serde_json::to_string(record)?])?; }
        }
        tx.commit()?;
        self.records += records.len();
        Ok(())
    }

    /// Replace the history with the shortest one, once it has grown long. `state` has to be what was stored.
    pub fn compact(&mut self, state: &State) -> Result<()> {
        if self.records < 20_000 + 4 * (state.local.len() + state.remote.len() + state.agreed.len()) { return Ok(()); }
        let records = state.records();
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM records", [])?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO records (data) VALUES (?1)")?;
            for record in &records { insert.execute(params![serde_json::to_string(record)?])?; }
        }
        tx.commit()?;
        self.records = records.len();
        Ok(())
    }
}
