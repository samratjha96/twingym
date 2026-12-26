use super::World;
use super::schema::init_schema;
use crate::chaos::ChaosState;
use crate::error::CoreError;
use crate::twin::ResourceSpec;
use rusqlite::{Connection, DatabaseName};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldPod {
    pub version: u32,
    pub clock: i64,
    pub id_counter: u64,
    pub chaos: HashMap<String, ChaosState>,
    pub db_bytes: Vec<u8>,
}

impl World {
    pub(super) fn export_pod_unlocked(&self) -> Result<WorldPod, CoreError> {
        let guard = self.inner_lock();
        let data = guard.conn.serialize(DatabaseName::Main)?;
        Ok(WorldPod {
            version: 1,
            clock: guard.clock,
            id_counter: guard.id_counter,
            chaos: guard.chaos.clone(),
            db_bytes: data.to_vec(),
        })
    }

    pub fn export_pod(&self) -> Result<WorldPod, CoreError> {
        let _op = self.lock_op();
        self.export_pod_unlocked()
    }

    pub fn import_pod(&self, pod: &WorldPod) -> Result<(), CoreError> {
        if pod.version != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "unsupported pod version: {}",
                pod.version
            )));
        }
        if pod.id_counter > i64::MAX as u64 {
            return Err(CoreError::InvalidArgument(
                "pod id_counter out of range".to_string(),
            ));
        }
        let _op = self.lock_op();
        let fresh = deserialize_pod_database(&pod.db_bytes)?;
        let resources = self.inner_lock().resources.clone();
        validate_pod_database(&fresh, &resources)?;
        self.install_pod(pod, fresh);
        Ok(())
    }

    fn install_pod(&self, pod: &WorldPod, conn: Connection) {
        let chaos = pod.chaos.clone();
        let mut guard = self.inner_lock();
        guard.conn = conn;
        guard.clock = pod.clock;
        guard.id_counter = pod.id_counter;
        guard.chaos = chaos;
    }

    pub fn snapshot(&self) -> Result<String, CoreError> {
        let _op = self.lock_op();
        self.snapshot_unlocked()
    }

    pub(crate) fn snapshot_unlocked(&self) -> Result<String, CoreError> {
        let pod = self.export_pod_unlocked()?;
        let mut guard = self.inner_lock();
        guard.snapshot_seq += 1;
        let id = format!("snap_{:06}", guard.snapshot_seq);
        guard.snapshots.insert(id.clone(), pod);
        Ok(id)
    }

    pub fn restore(&self, snapshot_id: &str) -> Result<(), CoreError> {
        let _op = self.lock_op();
        let pod = {
            let guard = self.inner_lock();
            guard
                .snapshots
                .get(snapshot_id)
                .cloned()
                .ok_or_else(|| CoreError::NotFound {
                    resource: "snapshot".to_string(),
                    id: snapshot_id.to_string(),
                })?
        };
        let conn = deserialize_pod_database(&pod.db_bytes)?;
        self.install_pod(&pod, conn);
        Ok(())
    }

    pub fn list_snapshots(&self) -> Vec<String> {
        let guard = self.inner_lock();
        let mut keys: Vec<String> = guard.snapshots.keys().cloned().collect();
        keys.sort();
        keys
    }
}

pub(super) fn deserialize_pod_database(bytes: &[u8]) -> Result<Connection, CoreError> {
    let size = bytes.len();
    if size == 0 {
        return Err(CoreError::InvalidArgument("empty pod database".to_string()));
    }
    let mut conn = Connection::open_in_memory()?;
    conn.pragma_update(None, "trusted_schema", false)?;
    let raw = unsafe { rusqlite::ffi::sqlite3_malloc64(size as u64) } as *mut u8;
    let ptr = std::ptr::NonNull::new(raw)
        .ok_or_else(|| CoreError::InvalidArgument("sqlite3_malloc64 failed".to_string()))?;
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr(), size);
        let owned = rusqlite::serialize::OwnedData::from_raw_nonnull(ptr, size);
        conn.deserialize(DatabaseName::Main, owned, false)?;
    }
    Ok(conn)
}

fn validate_pod_database(conn: &Connection, resources: &[ResourceSpec]) -> Result<(), CoreError> {
    fn schema(conn: &Connection) -> rusqlite::Result<Vec<[Option<String>; 4]>> {
        let mut stmt = conn.prepare(
            "SELECT type, name, tbl_name, sql FROM main.sqlite_schema ORDER BY type, name",
        )?;
        stmt.query_map([], |row| {
            Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?])
        })?
        .collect()
    }

    let expected = Connection::open_in_memory()?;
    init_schema(&expected, resources)?;
    if schema(conn)? != schema(&expected)? {
        return Err(CoreError::InvalidArgument(
            "pod database schema does not match this world".to_string(),
        ));
    }
    let integrity: String =
        conn.query_row("PRAGMA main.integrity_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(CoreError::InvalidArgument(
            "pod database failed SQLite integrity check".to_string(),
        ));
    }
    Ok(())
}
