//! The client's own memory, in one small SQLite file: what both sides looked like at the last sync of every path
//! (the common ancestor the planner needs), and the activity list the person sees. Nothing here is business data.
use crate::error::Result;
use crate::model::{Base, Kind};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

const KEEP_ACTIVITY: i64 = 500;

pub struct Store { conn: Mutex<Connection> }

#[derive(Clone, Debug, PartialEq)]
pub struct ActivityItem { pub id: i64, pub at: i64, pub kind: String, pub path: String, pub detail: String, pub ok: bool }

pub fn now_secs() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) }

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        Store::from(Connection::open(path)?)
    }
    pub fn memory() -> Result<Store> { Store::from(Connection::open_in_memory()?) }
    fn from(conn: Connection) -> Result<Store> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS entries(pair_id TEXT NOT NULL, path TEXT NOT NULL, kind TEXT NOT NULL, remote_id TEXT NOT NULL, remote_version INTEGER NOT NULL,
               remote_digest TEXT NOT NULL, local_digest TEXT NOT NULL, size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, PRIMARY KEY(pair_id, path));
             CREATE TABLE IF NOT EXISTS activity(id INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL, kind TEXT NOT NULL, path TEXT NOT NULL, detail TEXT NOT NULL, ok INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )?;
        Ok(Store { conn: Mutex::new(conn) })
    }
    fn db(&self) -> std::sync::MutexGuard<'_, Connection> { self.conn.lock().unwrap_or_else(|p| p.into_inner()) }

    pub fn base(&self, pair: &str) -> Result<HashMap<String, Base>> {
        let db = self.db();
        let mut st = db.prepare("SELECT path, kind, remote_id, remote_version, remote_digest, local_digest, size, mtime_ns FROM entries WHERE pair_id = ?1")?;
        let rows = st.query_map(params![pair], |r| Ok((r.get::<_, String>(0)?, Base {
            kind: Kind::parse(&r.get::<_, String>(1)?), remote_id: r.get(2)?, remote_version: r.get(3)?, remote_digest: r.get(4)?, local_digest: r.get(5)?,
            size: r.get::<_, i64>(6)? as u64, mtime_ns: r.get(7)?,
        })))?;
        let mut map = HashMap::new();
        for row in rows { let (p, b) = row?; map.insert(p, b); }
        Ok(map)
    }
    /// What one path of a pair looked like when it was last sent.
    pub fn entry(&self, pair: &str, path: &str) -> Option<Base> {
        self.db().query_row("SELECT kind, remote_id, remote_version, remote_digest, local_digest, size, mtime_ns FROM entries WHERE pair_id = ?1 AND path = ?2", params![pair, path], |r| Ok(Base {
            kind: Kind::parse(&r.get::<_, String>(0)?), remote_id: r.get(1)?, remote_version: r.get(2)?, remote_digest: r.get(3)?, local_digest: r.get(4)?,
            size: r.get::<_, i64>(5)? as u64, mtime_ns: r.get(6)?,
        })).ok()
    }
    pub fn has_entries(&self, pair: &str) -> bool { self.db().query_row("SELECT 1 FROM entries WHERE pair_id = ?1 LIMIT 1", params![pair], |_| Ok(())).is_ok() }

    pub fn put(&self, pair: &str, path: &str, b: &Base) -> Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO entries(pair_id,path,kind,remote_id,remote_version,remote_digest,local_digest,size,mtime_ns) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![pair, path, b.kind.as_str(), b.remote_id, b.remote_version, b.remote_digest, b.local_digest, b.size as i64, b.mtime_ns],
        )?;
        Ok(())
    }
    pub fn remove(&self, pair: &str, path: &str) -> Result<()> { self.db().execute("DELETE FROM entries WHERE pair_id=?1 AND path=?2", params![pair, path])?; Ok(()) }
    pub fn clear_pair(&self, pair: &str) -> Result<()> { self.db().execute("DELETE FROM entries WHERE pair_id=?1", params![pair])?; Ok(()) }
    pub fn clear_all(&self) -> Result<()> { self.db().execute_batch("DELETE FROM entries; DELETE FROM kv;")?; Ok(()) }

    pub fn log(&self, kind: &str, path: &str, detail: &str, ok: bool) -> Result<()> {
        let db = self.db();
        db.execute("INSERT INTO activity(at,kind,path,detail,ok) VALUES(?1,?2,?3,?4,?5)", params![now_secs(), kind, path, detail, ok as i64])?;
        db.execute("DELETE FROM activity WHERE id <= (SELECT MAX(id) FROM activity) - ?1", params![KEEP_ACTIVITY])?;
        Ok(())
    }
    pub fn recent(&self, limit: usize) -> Result<Vec<ActivityItem>> {
        let db = self.db();
        let mut st = db.prepare("SELECT id, at, kind, path, detail, ok FROM activity ORDER BY id DESC LIMIT ?1")?;
        let rows = st.query_map(params![limit as i64], |r| Ok(ActivityItem { id: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, path: r.get(3)?, detail: r.get(4)?, ok: r.get::<_, i64>(5)? != 0 }))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
    pub fn kv_get(&self, k: &str) -> Option<String> { self.db().query_row("SELECT v FROM kv WHERE k=?1", params![k], |r| r.get(0)).ok() }
    pub fn kv_set(&self, k: &str, v: &str) -> Result<()> { self.db().execute("INSERT OR REPLACE INTO kv(k,v) VALUES(?1,?2)", params![k, v])?; Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn b(v: i64) -> Base { Base { kind: Kind::File, remote_id: "f".into(), remote_version: v, remote_digest: "sha256:a".into(), local_digest: "sha256:b".into(), size: 3, mtime_ns: 9 } }
    #[test]
    fn entries_are_kept_per_pair_and_replaced() {
        let s = Store::memory().unwrap();
        s.put("p1", "a/b.txt", &b(1)).unwrap();
        s.put("p1", "a/b.txt", &b(2)).unwrap();
        s.put("p2", "a/b.txt", &b(7)).unwrap();
        assert_eq!(s.base("p1").unwrap()["a/b.txt"].remote_version, 2);
        s.remove("p1", "a/b.txt").unwrap();
        assert!(s.base("p1").unwrap().is_empty());
        assert_eq!(s.base("p2").unwrap().len(), 1);
    }
    #[test]
    fn the_activity_list_is_newest_first_and_pruned() {
        let s = Store::memory().unwrap();
        for i in 0..520 { s.log("upload", &format!("f{i}"), "", true).unwrap(); }
        let r = s.recent(3).unwrap();
        assert_eq!(r[0].path, "f519");
        let all = s.recent(10_000).unwrap();
        assert!(all.len() <= (KEEP_ACTIVITY + 1) as usize);
    }
    #[test]
    fn small_values_are_remembered() {
        let s = Store::memory().unwrap();
        assert_eq!(s.kv_get("x"), None);
        s.kv_set("x", "1").unwrap(); s.kv_set("x", "2").unwrap();
        assert_eq!(s.kv_get("x").as_deref(), Some("2"));
    }
}
