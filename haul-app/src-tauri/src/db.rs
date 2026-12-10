//! One SQLite file holds every download, its pieces and the settings (IDM spreads these over the registry).

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path, sync::Mutex};

pub struct Db(Mutex<Connection>);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Download {
    pub id: i64,
    pub url: String,
    pub final_url: Option<String>,
    pub kind: String, // http | video | torrent
    pub file_name: String,
    pub name_auto: bool,
    pub save_dir: String,
    pub size: Option<i64>,
    pub downloaded: i64,
    pub status: String, // queued | running | paused | done | error
    pub resumable: bool,
    pub connections: i64,
    pub speed_limit: i64,
    pub headers: String,
    pub checksum_algo: Option<String>,
    pub checksum_expected: Option<String>,
    pub checksum_state: Option<String>, // checking | ok | mismatch | none
    pub error: Option<String>,
    pub format_id: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub source: Option<String>,
    pub after: String, // json: {"open":bool,"sleep":bool}
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Seg {
    pub start: i64,
    pub end: i64, // inclusive, -1 when the size is unknown
    pub pos: i64,
}

const COLS: &str = "id,url,final_url,kind,file_name,name_auto,save_dir,size,downloaded,status,resumable,connections,speed_limit,headers,checksum_algo,checksum_expected,checksum_state,error,format_id,created_at,finished_at,source,after";

fn row_to(r: &Row) -> rusqlite::Result<Download> {
    Ok(Download {
        id: r.get(0)?,
        url: r.get(1)?,
        final_url: r.get(2)?,
        kind: r.get(3)?,
        file_name: r.get(4)?,
        name_auto: r.get::<_, i64>(5)? != 0,
        save_dir: r.get(6)?,
        size: r.get(7)?,
        downloaded: r.get(8)?,
        status: r.get(9)?,
        resumable: r.get::<_, i64>(10)? != 0,
        connections: r.get(11)?,
        speed_limit: r.get(12)?,
        headers: r.get(13)?,
        checksum_algo: r.get(14)?,
        checksum_expected: r.get(15)?,
        checksum_state: r.get(16)?,
        error: r.get(17)?,
        format_id: r.get(18)?,
        created_at: r.get(19)?,
        finished_at: r.get(20)?,
        source: r.get(21)?,
        after: r.get(22)?,
    })
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS downloads(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               url TEXT NOT NULL, final_url TEXT, kind TEXT NOT NULL DEFAULT 'http',
               file_name TEXT NOT NULL, name_auto INTEGER NOT NULL DEFAULT 1, save_dir TEXT NOT NULL,
               size INTEGER, downloaded INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL,
               resumable INTEGER NOT NULL DEFAULT 0, connections INTEGER NOT NULL DEFAULT 8,
               speed_limit INTEGER NOT NULL DEFAULT 0, headers TEXT NOT NULL DEFAULT '{}',
               checksum_algo TEXT, checksum_expected TEXT, checksum_state TEXT, error TEXT,
               format_id TEXT, created_at INTEGER NOT NULL, finished_at INTEGER, source TEXT,
               after TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE IF NOT EXISTS segments(
               download_id INTEGER NOT NULL, idx INTEGER NOT NULL,
               start INTEGER NOT NULL, end_ INTEGER NOT NULL, pos INTEGER NOT NULL,
               PRIMARY KEY(download_id, idx));
             CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        // anything that was running when the app closed is paused, so it can be resumed
        c.execute("UPDATE downloads SET status='paused' WHERE status='running'", [])?;
        Ok(Db(Mutex::new(c)))
    }

    fn c(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list(&self) -> Result<Vec<Download>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM downloads ORDER BY id DESC"))?;
        let v = st.query_map([], row_to)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    pub fn get(&self, id: i64) -> Result<Download> {
        let c = self.c();
        Ok(c.query_row(&format!("SELECT {COLS} FROM downloads WHERE id=?1"), [id], row_to)?)
    }

    pub fn find_by_url(&self, url: &str) -> Result<Option<Download>> {
        let c = self.c();
        Ok(c
            .query_row(&format!("SELECT {COLS} FROM downloads WHERE url=?1 ORDER BY id DESC LIMIT 1"), [url], row_to)
            .optional()?)
    }

    pub fn queued(&self) -> Result<Vec<i64>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id FROM downloads WHERE status='queued' ORDER BY id ASC")?;
        let v = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(v)
    }


    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &self, url: &str, kind: &str, file_name: &str, name_auto: bool, save_dir: &str, connections: i64,
        headers: &str, checksum: Option<(String, String)>, format_id: Option<&str>, source: Option<&str>, status: &str,
    ) -> Result<i64> {
        let c = self.c();
        let (algo, hash) = checksum.map(|(a, h)| (Some(a), Some(h))).unwrap_or((None, None));
        c.execute(
            "INSERT INTO downloads(url,kind,file_name,name_auto,save_dir,connections,headers,checksum_algo,checksum_expected,format_id,source,status,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![url, kind, file_name, name_auto as i64, save_dir, connections, headers, algo, hash, format_id, source, status, now()],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn set_status(&self, id: i64, status: &str, error: Option<&str>) -> Result<()> {
        let fin = if status == "done" { Some(now()) } else { None };
        self.c().execute(
            "UPDATE downloads SET status=?2, error=?3, finished_at=COALESCE(?4, finished_at) WHERE id=?1",
            params![id, status, error, fin],
        )?;
        Ok(())
    }

    pub fn set_probe(&self, id: i64, final_url: &str, size: Option<i64>, resumable: bool, file_name: &str) -> Result<()> {
        self.c().execute(
            "UPDATE downloads SET final_url=?2, size=?3, resumable=?4, file_name=?5 WHERE id=?1",
            params![id, final_url, size, resumable as i64, file_name],
        )?;
        Ok(())
    }

    pub fn set_progress(&self, id: i64, downloaded: i64, size: Option<i64>) -> Result<()> {
        self.c().execute(
            "UPDATE downloads SET downloaded=?2, size=COALESCE(?3,size) WHERE id=?1",
            params![id, downloaded, size],
        )?;
        Ok(())
    }

    pub fn set_file_name(&self, id: i64, name: &str) -> Result<()> {
        self.c().execute("UPDATE downloads SET file_name=?2 WHERE id=?1", params![id, name])?;
        Ok(())
    }

    /// A download that turned out to be another kind (a web link that served a .torrent file).
    pub fn set_kind(&self, id: i64, kind: &str, save_dir: &str, file_name: &str) -> Result<()> {
        self.c().execute(
            "UPDATE downloads SET kind=?2, save_dir=?3, file_name=?4 WHERE id=?1",
            params![id, kind, save_dir, file_name],
        )?;
        Ok(())
    }

    pub fn set_headers(&self, id: i64, headers: &str) -> Result<()> {
        self.c().execute("UPDATE downloads SET headers=?2 WHERE id=?1", params![id, headers])?;
        Ok(())
    }

    pub fn set_speed_limit(&self, id: i64, bps: i64) -> Result<()> {
        self.c().execute("UPDATE downloads SET speed_limit=?2 WHERE id=?1", params![id, bps])?;
        Ok(())
    }

    pub fn set_after(&self, id: i64, after: &str) -> Result<()> {
        self.c().execute("UPDATE downloads SET after=?2 WHERE id=?1", params![id, after])?;
        Ok(())
    }

    pub fn set_checksum(&self, id: i64, algo: Option<&str>, expected: Option<&str>, state: Option<&str>) -> Result<()> {
        self.c().execute(
            "UPDATE downloads SET checksum_algo=COALESCE(?2,checksum_algo), checksum_expected=COALESCE(?3,checksum_expected), checksum_state=?4 WHERE id=?1",
            params![id, algo, expected, state],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        let c = self.c();
        c.execute("DELETE FROM segments WHERE download_id=?1", [id])?;
        c.execute("DELETE FROM downloads WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn segments(&self, id: i64) -> Result<Vec<Seg>> {
        let c = self.c();
        let mut st = c.prepare("SELECT start,end_,pos FROM segments WHERE download_id=?1 ORDER BY start")?;
        let v = st
            .query_map([id], |r| Ok(Seg { start: r.get(0)?, end: r.get(1)?, pos: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    pub fn save_segments(&self, id: i64, segs: &[Seg]) -> Result<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM segments WHERE download_id=?1", [id])?;
        for (i, s) in segs.iter().enumerate() {
            tx.execute(
                "INSERT INTO segments(download_id,idx,start,end_,pos) VALUES(?1,?2,?3,?4,?5)",
                params![id, i as i64, s.start, s.end, s.pos],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn clear_segments(&self, id: i64) -> Result<()> {
        self.c().execute("DELETE FROM segments WHERE download_id=?1", [id])?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Option<String> {
        self.c()
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.c().execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn settings(&self) -> Result<HashMap<String, String>> {
        let c = self.c();
        let mut st = c.prepare("SELECT key,value FROM settings")?;
        let v = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(v)
    }
}
