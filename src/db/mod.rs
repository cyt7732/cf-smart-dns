pub mod repo;
pub mod schema;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::Connection;

pub use repo::*;

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    /// Open or create the SQLite database in WAL mode with safe pragmas.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建数据库目录失败: {}", parent.display()))?;
        }

        let conn = Connection::open(path)
            .with_context(|| format!("打开 SQLite 数据库失败: {}", path.display()))?;
        Self::configure_and_init(conn, true)
    }

    /// Open an in-memory SQLite database (primarily for offline unit tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("打开内存 SQLite 数据库失败")?;
        Self::configure_and_init(conn, false)
    }

    fn configure_and_init(conn: Connection, enable_wal: bool) -> Result<Self> {
        if enable_wal {
            conn.pragma_update(None, "journal_mode", "WAL")
                .context("启用 SQLite WAL 模式失败")?;
        }
        conn.pragma_update(None, "synchronous", "NORMAL")
            .context("设置 SQLite synchronous=NORMAL 失败")?;
        conn.pragma_update(None, "busy_timeout", 5000_i64)
            .context("设置 SQLite busy_timeout=5000 失败")?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .context("启用 SQLite foreign_keys=ON 失败")?;

        let now_ts = Utc::now().timestamp();
        schema::init_schema(&conn, now_ts).context("初始化 SQLite Schema 失败")?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Query current `journal_mode` pragma (used by `--check`).
    pub fn journal_mode(&self) -> Result<String> {
        let conn = self.lock();
        let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        Ok(mode)
    }

    /// Perform a lightweight read-write roundtrip inside a rolled-back transaction (used by `--check`).
    pub fn verify_rw(&self) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let now = Utc::now().timestamp();
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('__selftest__', 'ok', ?1)",
            [now],
        )?;
        let val: String = tx.query_row(
            "SELECT value FROM settings WHERE key = '__selftest__'",
            [],
            |r| r.get(0),
        )?;
        anyhow::ensure!(val == "ok", "SQLite 读写回环校验不匹配");
        tx.rollback()?;
        Ok(())
    }
}
