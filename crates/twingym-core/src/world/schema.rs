use crate::error::CoreError;
use crate::twin::ResourceSpec;
use rusqlite::Connection;

pub(super) fn init_schema(conn: &Connection, resources: &[ResourceSpec]) -> Result<(), CoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS twin_idempotency (
            service TEXT NOT NULL,
            credential TEXT NOT NULL,
            key TEXT NOT NULL,
            method TEXT NOT NULL,
            path TEXT NOT NULL,
            params_hash TEXT NOT NULL,
            status INTEGER NOT NULL,
            body TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (service, credential, key)
        );
        CREATE TABLE IF NOT EXISTS twin_request_log (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            service TEXT NOT NULL,
            method TEXT NOT NULL,
            path TEXT NOT NULL,
            status INTEGER NOT NULL,
            timestamp INTEGER NOT NULL,
            request_id TEXT NOT NULL,
            replayed INTEGER NOT NULL DEFAULT 0,
            fault TEXT
        );
        CREATE TABLE IF NOT EXISTS twin_outbox (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            service TEXT NOT NULL,
            url TEXT NOT NULL,
            event_type TEXT NOT NULL,
            payload TEXT NOT NULL,
            headers TEXT NOT NULL,
            deliver_at INTEGER NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            delivered INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS twin_webhooks (
            id TEXT PRIMARY KEY,
            service TEXT NOT NULL,
            url TEXT NOT NULL,
            events TEXT NOT NULL,
            secret TEXT,
            created_at INTEGER NOT NULL
        );",
    )?;
    for res in resources {
        validate_ident(&res.table)?;
        let extra = if res.extra_columns_sql.trim().is_empty() {
            String::new()
        } else {
            format!(", {}", res.extra_columns_sql.trim())
        };
        let sql = format!(
            "CREATE TABLE IF NOT EXISTS {} (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL UNIQUE,
                data TEXT NOT NULL{}
            )",
            res.table, extra
        );
        conn.execute(&sql, [])?;
    }
    Ok(())
}

pub(super) fn validate_ident(name: &str) -> Result<(), CoreError> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(CoreError::InvalidArgument(format!(
            "invalid SQL identifier: {name}"
        )));
    }
    Ok(())
}
