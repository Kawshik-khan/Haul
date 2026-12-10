//! The license database. SQLite, one writer at a time behind a mutex, so two devices
//! activating the same key at once cannot both win.
//! Plaintext keys are never written here: only `keys::hash`.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::{path::Path, sync::Mutex};

pub struct Store(Mutex<Connection>);

pub enum Activation {
    /// `expires`: end of a 1-year license, None for lifetime.
    Ok { lid: String, plan: String, expires: Option<i64> },
    /// A 1-year license whose year is over: it can be renewed from the admin panel.
    Expired,
    Invalid,
    AlreadyUsed,
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub const TRIAL_SECS: i64 = 72 * 3600;
/// A 1-year license runs this long from its first activation; each renewal adds the same again.
pub const YEAR_SECS: i64 = 365 * 24 * 3600;

/// When a license of this plan, first used at `used_at`, ends. None: never.
fn ends(plan: &str, expires_at: Option<i64>, used_at: i64) -> Option<i64> {
    (plan == "1year").then(|| expires_at.unwrap_or(used_at + YEAR_SECS))
}

fn lid_of(key_id: i64) -> String {
    format!("lic_{key_id}")
}
fn key_id_of(lid: &str) -> Option<i64> {
    lid.strip_prefix("lic_")?.parse().ok()
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS license_keys(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               key_hash BLOB NOT NULL UNIQUE,
               status TEXT NOT NULL DEFAULT 'unused',      -- unused | used | revoked
               plan TEXT NOT NULL DEFAULT 'lifetime',
               max_devices INTEGER NOT NULL DEFAULT 1,
               order_ref TEXT,
               created_at INTEGER NOT NULL,
               used_at INTEGER,
               revoked_at INTEGER);
             CREATE TABLE IF NOT EXISTS activations(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               key_id INTEGER NOT NULL REFERENCES license_keys(id),
               device_hash TEXT NOT NULL,
               activated_at INTEGER NOT NULL,
               last_refresh INTEGER,
               deactivated_at INTEGER,
               UNIQUE(key_id, device_hash));
             CREATE TABLE IF NOT EXISTS trials(
               device_hash TEXT PRIMARY KEY,
               started_at INTEGER NOT NULL,
               expires_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS audit_log(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               at INTEGER NOT NULL,
               event TEXT NOT NULL,
               key_id INTEGER,
               device_hash TEXT,
               ip_hash TEXT);
             CREATE INDEX IF NOT EXISTS audit_dev ON audit_log(device_hash, event, at);
             CREATE INDEX IF NOT EXISTS audit_at ON audit_log(event, at);
             CREATE TABLE IF NOT EXISTS key_requests(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               at INTEGER NOT NULL,
               email TEXT NOT NULL,
               payment TEXT NOT NULL,                       -- bkash | nagad | other
               trx_id TEXT NOT NULL,
               sender TEXT,
               note TEXT,
               device_hash TEXT,
               status TEXT NOT NULL DEFAULT 'new',          -- new | done | rejected
               key_id INTEGER,
               handled_at INTEGER);
             CREATE INDEX IF NOT EXISTS req_status ON key_requests(status, id);",
        )?;
        // added with the 1-year plan: databases from before get the column
        let has: bool = c.prepare("SELECT 1 FROM pragma_table_info('license_keys') WHERE name='expires_at'")?.exists([])?;
        if !has {
            c.execute_batch("ALTER TABLE license_keys ADD COLUMN expires_at INTEGER")?;
        }
        Ok(Store(Mutex::new(c)))
    }

    fn c(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn insert_key(&self, hash: &[u8], plan: &str, max_devices: i64, order_ref: Option<&str>) -> Result<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO license_keys(key_hash, plan, max_devices, order_ref, created_at) VALUES(?1,?2,?3,?4,?5)",
            params![hash, plan, max_devices, order_ref, now()],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// The device's trial. A device that already had one gets the same dates back,
    /// so reinstalling or wiping the app's data does not start a new trial.
    /// `claimed_start` (the app's own first-run time, kept while it was offline) may only move it earlier.
    pub fn trial(&self, device: &str, claimed_start: Option<i64>) -> Result<(i64, i64)> {
        let c = self.c();
        if let Some(t) = c
            .query_row("SELECT started_at, expires_at FROM trials WHERE device_hash=?1", [device], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        {
            return Ok(t);
        }
        let n = now();
        let started = claimed_start.filter(|&s| s > 0).map_or(n, |s| s.min(n));
        let expires = started + TRIAL_SECS;
        c.execute("INSERT INTO trials(device_hash, started_at, expires_at) VALUES(?1,?2,?3)", params![device, started, expires])?;
        Ok((started, expires))
    }

    pub fn activate(&self, hash: &[u8], device: &str) -> Result<(Activation, Option<i64>)> {
        let mut c = self.c();
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(i64, String, String, i64, Option<i64>)> = tx
            .query_row("SELECT id, status, plan, max_devices, expires_at FROM license_keys WHERE key_hash=?1", [hash], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?;
        let Some((id, status, plan, max_devices, expires_at)) = row else { return Ok((Activation::Invalid, None)) };
        if status == "revoked" {
            return Ok((Activation::Invalid, Some(id)));
        }
        let n = now();
        // the year starts at the first activation, not when the key was made
        let expires = ends(&plan, expires_at, n);
        if expires.is_some_and(|e| e <= n) {
            return Ok((Activation::Expired, Some(id)));
        }
        let mine: Option<Option<i64>> = tx
            .query_row("SELECT deactivated_at FROM activations WHERE key_id=?1 AND device_hash=?2", params![id, device], |r| r.get(0))
            .optional()?;
        if let Some(None) = mine {
            // already active on this device: asking again just hands back a fresh token
            return Ok((Activation::Ok { lid: lid_of(id), plan, expires }, Some(id)));
        }
        let active: i64 =
            tx.query_row("SELECT COUNT(*) FROM activations WHERE key_id=?1 AND deactivated_at IS NULL", [id], |r| r.get(0))?;
        if active >= max_devices {
            return Ok((Activation::AlreadyUsed, Some(id)));
        }
        tx.execute(
            "INSERT INTO activations(key_id, device_hash, activated_at) VALUES(?1,?2,?3)
             ON CONFLICT(key_id, device_hash) DO UPDATE SET activated_at=?3, deactivated_at=NULL",
            params![id, device, n],
        )?;
        tx.execute("UPDATE license_keys SET status='used', used_at=COALESCE(used_at, ?2), expires_at=?3 WHERE id=?1", params![id, n, expires])?;
        tx.commit()?;
        Ok((Activation::Ok { lid: lid_of(id), plan, expires }, Some(id)))
    }

    /// The plan and its end, if this license is still on this device (not revoked, not deactivated).
    /// An expired 1-year license still answers, with its end in the past, so the app can say
    /// "renew" rather than "turned off", and unlocks by itself once it is renewed.
    pub fn refresh(&self, lid: &str, device: &str) -> Result<Option<(String, Option<i64>)>> {
        let Some(id) = key_id_of(lid) else { return Ok(None) };
        let c = self.c();
        let plan: Option<(String, Option<i64>)> = c
            .query_row(
                "SELECT k.plan, k.expires_at, COALESCE(k.used_at, a.activated_at) FROM license_keys k JOIN activations a ON a.key_id=k.id
                 WHERE k.id=?1 AND a.device_hash=?2 AND k.status!='revoked' AND a.deactivated_at IS NULL",
                params![id, device],
                |r| {
                    let plan: String = r.get(0)?;
                    let e = ends(&plan, r.get(1)?, r.get(2)?);
                    Ok((plan, e))
                },
            )
            .optional()?;
        if plan.is_some() {
            c.execute("UPDATE activations SET last_refresh=?3 WHERE key_id=?1 AND device_hash=?2", params![id, device, now()])?;
        }
        Ok(plan)
    }

    pub fn deactivate(&self, lid: &str, device: &str) -> Result<bool> {
        let Some(id) = key_id_of(lid) else { return Ok(false) };
        let n = self.c().execute(
            "UPDATE activations SET deactivated_at=?3 WHERE key_id=?1 AND device_hash=?2 AND deactivated_at IS NULL",
            params![id, device, now()],
        )?;
        Ok(n > 0)
    }

    pub fn revoke(&self, hash: &[u8]) -> Result<bool> {
        Ok(self.c().execute("UPDATE license_keys SET status='revoked', revoked_at=?2 WHERE key_hash=?1", params![hash, now()])? > 0)
    }

    /// Frees every device bound to the key, e.g. after the buyer reinstalled Windows.
    pub fn reset(&self, hash: &[u8]) -> Result<usize> {
        let c = self.c();
        Ok(c.execute(
            "UPDATE activations SET deactivated_at=?2
             WHERE deactivated_at IS NULL AND key_id=(SELECT id FROM license_keys WHERE key_hash=?1)",
            params![hash, now()],
        )?)
    }

    pub fn audit(&self, event: &str, key_id: Option<i64>, device: Option<&str>, ip_hash: &str) {
        let _ = self.c().execute(
            "INSERT INTO audit_log(at, event, key_id, device_hash, ip_hash) VALUES(?1,?2,?3,?4,?5)",
            params![now(), event, key_id, device, ip_hash],
        );
    }

    pub fn device_fails(&self, device: &str, since: i64) -> i64 {
        self.c()
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE device_hash=?1 AND event='activate_fail' AND at>=?2",
                params![device, since],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    pub fn all_fails(&self, since: i64) -> i64 {
        self.c()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE event='activate_fail' AND at>=?1", [since], |r| r.get(0))
            .unwrap_or(0)
    }
}

// ---------- what the admin panel reads and does ----------

#[derive(serde::Serialize)]
pub struct Totals {
    pub keys: i64,
    pub active: i64,
    pub unused: i64,
    pub revoked: i64,
    pub expired: i64,
    pub trials_running: i64,
}

#[derive(serde::Serialize)]
pub struct LicenseRow {
    pub id: i64,
    pub lid: String,
    pub order_ref: Option<String>,
    pub plan: String,
    pub max_devices: i64,
    pub active_devices: i64,
    /// active | unused | free (every PC freed) | expired | revoked
    pub status: String,
    /// End of a 1-year license once activated; None for lifetime or not activated yet.
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub used_at: Option<i64>,
    pub last_seen: Option<i64>,
    pub hash_prefix: String,
}

#[derive(serde::Serialize)]
pub struct ActivationRow {
    pub device_hash: String,
    pub activated_at: i64,
    pub last_refresh: Option<i64>,
    pub deactivated_at: Option<i64>,
}

#[derive(serde::Serialize)]
pub struct AuditRow {
    pub at: i64,
    pub event: String,
    pub key_id: Option<i64>,
    pub device_hash: Option<String>,
    pub ip_hash: Option<String>,
}

pub struct NewRequest {
    pub email: String,
    pub payment: String,
    pub trx_id: String,
    pub sender: Option<String>,
    pub note: Option<String>,
    pub device_hash: Option<String>,
}

#[derive(serde::Serialize)]
pub struct RequestRow {
    pub id: i64,
    pub at: i64,
    pub email: String,
    pub payment: String,
    pub trx_id: String,
    pub sender: Option<String>,
    pub note: Option<String>,
    pub device_hash: Option<String>,
    pub status: String,
    pub key_id: Option<i64>,
    pub handled_at: Option<i64>,
}

fn request_row(r: &rusqlite::Row) -> rusqlite::Result<RequestRow> {
    Ok(RequestRow {
        id: r.get(0)?,
        at: r.get(1)?,
        email: r.get(2)?,
        payment: r.get(3)?,
        trx_id: r.get(4)?,
        sender: r.get(5)?,
        note: r.get(6)?,
        device_hash: r.get(7)?,
        status: r.get(8)?,
        key_id: r.get(9)?,
        handled_at: r.get(10)?,
    })
}

const LICENSE_SELECT: &str = "SELECT k.id, k.order_ref, k.plan, k.max_devices,
    (SELECT COUNT(*) FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL) AS active_devices,
    k.status, k.created_at, k.used_at,
    (SELECT MAX(MAX(a.activated_at, COALESCE(a.last_refresh, 0))) FROM activations a WHERE a.key_id=k.id) AS last_seen,
    k.key_hash, k.expires_at
  FROM license_keys k";

fn license_row(r: &rusqlite::Row) -> rusqlite::Result<LicenseRow> {
    let id: i64 = r.get(0)?;
    let active_devices: i64 = r.get(4)?;
    let raw: String = r.get(5)?;
    let expires_at: Option<i64> = r.get(10)?;
    let status = match raw.as_str() {
        "revoked" => "revoked",
        "unused" => "unused",
        _ if expires_at.is_some_and(|e| e <= now()) => "expired",
        _ if active_devices > 0 => "active",
        _ => "free",
    };
    let hash: Vec<u8> = r.get(9)?;
    Ok(LicenseRow {
        id,
        lid: lid_of(id),
        order_ref: r.get(1)?,
        plan: r.get(2)?,
        max_devices: r.get(3)?,
        active_devices,
        status: status.into(),
        expires_at,
        created_at: r.get(6)?,
        used_at: r.get(7)?,
        last_seen: r.get(8)?,
        hash_prefix: hex::encode(&hash[..hash.len().min(6)]),
    })
}

fn audit_row(r: &rusqlite::Row) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow { at: r.get(0)?, event: r.get(1)?, key_id: r.get(2)?, device_hash: r.get(3)?, ip_hash: r.get(4)? })
}

impl Store {
    pub fn key_id_of(lid: &str) -> Option<i64> {
        key_id_of(lid)
    }

    pub fn totals(&self) -> Result<Totals> {
        let c = self.c();
        let n = |sql: &str| -> Result<i64> { Ok(c.query_row(sql, [], |r| r.get(0))?) };
        let trials_running: i64 = c.query_row(
            "SELECT COUNT(*) FROM trials t WHERE t.expires_at > ?1
             AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)",
            [now()],
            |r| r.get(0),
        )?;
        Ok(Totals {
            keys: n("SELECT COUNT(*) FROM license_keys")?,
            active: n("SELECT COUNT(*) FROM license_keys k WHERE status='used' AND (k.expires_at IS NULL OR k.expires_at > strftime('%s','now')) AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)")?,
            unused: n("SELECT COUNT(*) FROM license_keys WHERE status='unused'")?,
            revoked: n("SELECT COUNT(*) FROM license_keys WHERE status='revoked'")?,
            expired: n("SELECT COUNT(*) FROM license_keys WHERE status='used' AND expires_at <= strftime('%s','now')")?,
            trials_running,
        })
    }

    /// One page of licenses, newest first. `filter`: all | active | unused | expired | revoked.
    /// `q` matches the order text, or a license id written as 1243 or lic_1243.
    pub fn licenses(&self, filter: &str, q: &str, limit: i64, offset: i64) -> Result<(Vec<LicenseRow>, i64)> {
        let mut wh = vec!["1=1".to_string()];
        match filter {
            "expired" => wh.push("k.status='used' AND k.expires_at <= strftime('%s','now')".into()),
            "active" => wh.push("k.status='used' AND (k.expires_at IS NULL OR k.expires_at > strftime('%s','now')) AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)".into()),
            "unused" => wh.push("k.status='unused'".into()),
            "revoked" => wh.push("k.status='revoked'".into()),
            _ => {}
        }
        let q = q.trim();
        let id_q = q.strip_prefix("lic_").unwrap_or(q).parse::<i64>().ok();
        if !q.is_empty() {
            wh.push("(k.order_ref LIKE ?1 ESCAPE '\\' OR k.id = ?2)".into());
        }
        let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let id_v = id_q.unwrap_or(-1);
        let wsql = wh.join(" AND ");
        let c = self.c();
        let total: i64 = if q.is_empty() {
            c.query_row(&format!("SELECT COUNT(*) FROM license_keys k WHERE {wsql}"), [], |r| r.get(0))?
        } else {
            c.query_row(&format!("SELECT COUNT(*) FROM license_keys k WHERE {wsql}"), params![like, id_v], |r| r.get(0))?
        };
        let sql = format!("{LICENSE_SELECT} WHERE {wsql} ORDER BY k.id DESC LIMIT {} OFFSET {}", limit.clamp(1, 500), offset.max(0));
        let mut st = c.prepare(&sql)?;
        let rows = if q.is_empty() {
            st.query_map([], license_row)?.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            st.query_map(params![like, id_v], license_row)?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok((rows, total))
    }

    pub fn license(&self, id: i64) -> Result<Option<LicenseRow>> {
        Ok(self.c().query_row(&format!("{LICENSE_SELECT} WHERE k.id=?1"), [id], license_row).optional()?)
    }

    pub fn activations_of(&self, id: i64) -> Result<Vec<ActivationRow>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT device_hash, activated_at, last_refresh, deactivated_at FROM activations WHERE key_id=?1
             ORDER BY deactivated_at IS NOT NULL, activated_at DESC",
        )?;
        let v = st
            .query_map([id], |r| Ok(ActivationRow { device_hash: r.get(0)?, activated_at: r.get(1)?, last_refresh: r.get(2)?, deactivated_at: r.get(3)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    pub fn history_of(&self, id: i64, limit: i64) -> Result<Vec<AuditRow>> {
        let c = self.c();
        let mut st = c.prepare("SELECT at, event, key_id, device_hash, ip_hash FROM audit_log WHERE key_id=?1 ORDER BY id DESC LIMIT ?2")?;
        let v = st.query_map(params![id, limit], audit_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    /// Latest audit entries; `events` empty means all.
    pub fn audit_log(&self, events: &[&str], limit: i64) -> Result<Vec<AuditRow>> {
        let c = self.c();
        let filter = if events.is_empty() {
            String::new()
        } else {
            format!("WHERE event IN ({})", events.iter().map(|_| "?").collect::<Vec<_>>().join(","))
        };
        let mut st = c.prepare(&format!("SELECT at, event, key_id, device_hash, ip_hash FROM audit_log {filter} ORDER BY id DESC LIMIT {}", limit.clamp(1, 1000)))?;
        let v = st.query_map(rusqlite::params_from_iter(events.iter()), audit_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    pub fn count_event(&self, event: &str, since: i64) -> i64 {
        self.c()
            .query_row("SELECT COUNT(*) FROM audit_log WHERE event=?1 AND at>=?2", params![event, since], |r| r.get(0))
            .unwrap_or(0)
    }

    /// Wrong keys per hour for the last 24 hours, oldest first.
    pub fn fails_by_hour(&self) -> Result<Vec<i64>> {
        let n = now();
        let start = (n / 3600 - 23) * 3600;
        let c = self.c();
        let mut st = c.prepare("SELECT (at - ?1) / 3600, COUNT(*) FROM audit_log WHERE event='activate_fail' AND at>=?1 GROUP BY 1")?;
        let mut out = vec![0i64; 24];
        for r in st.query_map([start], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
            let (h, k) = r?;
            if (0..24).contains(&h) {
                out[h as usize] = k;
            }
        }
        Ok(out)
    }

    /// Devices over the daily wrong-key limit right now.
    pub fn blocked_devices(&self, limit: i64) -> i64 {
        self.c()
            .query_row(
                "SELECT COUNT(*) FROM (SELECT device_hash FROM audit_log WHERE event='activate_fail' AND at>=?1 AND device_hash IS NOT NULL
                 GROUP BY device_hash HAVING COUNT(*) >= ?2)",
                params![now() - 86400, limit],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    pub fn revoke_id(&self, id: i64) -> Result<bool> {
        Ok(self.c().execute("UPDATE license_keys SET status='revoked', revoked_at=?2 WHERE id=?1 AND status!='revoked'", params![id, now()])? > 0)
    }

    pub fn reset_id(&self, id: i64) -> Result<usize> {
        Ok(self.c().execute("UPDATE activations SET deactivated_at=?2 WHERE key_id=?1 AND deactivated_at IS NULL", params![id, now()])?)
    }

    /// Adds a year to a 1-year license: from its end, or from today if it already ran out.
    /// Returns the new end, or None if there is nothing to renew (lifetime, revoked, never activated).
    pub fn renew_id(&self, id: i64) -> Result<Option<i64>> {
        let c = self.c();
        let n = now();
        let row: Option<(String, String, Option<i64>, Option<i64>)> = c
            .query_row("SELECT plan, status, expires_at, used_at FROM license_keys WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?;
        let Some((plan, status, expires_at, used_at)) = row else { return Ok(None) };
        if plan != "1year" || status == "revoked" {
            return Ok(None);
        }
        let Some(used) = used_at else { return Ok(None) };
        let end = ends(&plan, expires_at, used).unwrap_or(n).max(n) + YEAR_SECS;
        c.execute("UPDATE license_keys SET expires_at=?2 WHERE id=?1", params![id, end])?;
        Ok(Some(end))
    }

    pub fn set_expires(&self, id: i64, expires_at: Option<i64>) -> Result<()> {
        self.c().execute("UPDATE license_keys SET expires_at=?2 WHERE id=?1", params![id, expires_at])?;
        Ok(())
    }

    // ---------- key requests: a buyer paid and asks for a key from the app ----------

    pub fn add_request(&self, r: &NewRequest) -> Result<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO key_requests(at, email, payment, trx_id, sender, note, device_hash) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![now(), r.email, r.payment, r.trx_id, r.sender, r.note, r.device_hash],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Requests from this PC since `since`, so one PC can't flood the list.
    pub fn requests_from(&self, device: &str, since: i64) -> i64 {
        self.c()
            .query_row("SELECT COUNT(*) FROM key_requests WHERE device_hash=?1 AND at>=?2", params![device, since], |r| r.get(0))
            .unwrap_or(0)
    }

    /// A request with this transaction id that is still open or already got a key.
    pub fn trx_seen(&self, trx_id: &str) -> bool {
        self.c()
            .query_row("SELECT 1 FROM key_requests WHERE trx_id=?1 COLLATE NOCASE AND status!='rejected'", [trx_id], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// `status`: new | done | rejected | all. Newest first.
    pub fn requests(&self, status: &str, limit: i64) -> Result<Vec<RequestRow>> {
        let c = self.c();
        let wh = if matches!(status, "new" | "done" | "rejected") { "WHERE status=?1" } else { "WHERE ?1=?1" };
        let mut st = c.prepare(&format!(
            "SELECT id, at, email, payment, trx_id, sender, note, device_hash, status, key_id, handled_at FROM key_requests {wh}
             ORDER BY id DESC LIMIT {}",
            limit.clamp(1, 500)
        ))?;
        let v = st.query_map([status], request_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    }

    pub fn request(&self, id: i64) -> Result<Option<RequestRow>> {
        Ok(self
            .c()
            .query_row(
                "SELECT id, at, email, payment, trx_id, sender, note, device_hash, status, key_id, handled_at FROM key_requests WHERE id=?1",
                [id],
                request_row,
            )
            .optional()?)
    }

    pub fn count_requests(&self, status: &str) -> i64 {
        self.c().query_row("SELECT COUNT(*) FROM key_requests WHERE status=?1", [status], |r| r.get(0)).unwrap_or(0)
    }

    /// Marks a request handled. Only an open request changes, so two clicks can't make two keys.
    pub fn close_request(&self, id: i64, status: &str, key_id: Option<i64>) -> Result<bool> {
        Ok(self.c().execute(
            "UPDATE key_requests SET status=?2, key_id=?3, handled_at=?4 WHERE id=?1 AND status='new'",
            params![id, status, key_id, now()],
        )? > 0)
    }

    pub fn set_request_key(&self, id: i64, key_id: i64) -> Result<()> {
        self.c().execute("UPDATE key_requests SET key_id=?2 WHERE id=?1", params![id, key_id])?;
        Ok(())
    }

    /// Making the key failed after the request was claimed: put it back in the list.
    pub fn reopen_after_failure(&self, id: i64) -> Result<()> {
        self.c().execute("UPDATE key_requests SET status='new', handled_at=NULL WHERE id=?1 AND key_id IS NULL", [id])?;
        Ok(())
    }

    pub fn reopen_request(&self, id: i64) -> Result<bool> {
        Ok(self.c().execute("UPDATE key_requests SET status='new', handled_at=NULL WHERE id=?1 AND status='rejected'", [id])? > 0)
    }

    pub fn free_device(&self, id: i64, device: &str) -> Result<bool> {
        Ok(self.c().execute(
            "UPDATE activations SET deactivated_at=?3 WHERE key_id=?1 AND device_hash=?2 AND deactivated_at IS NULL",
            params![id, device, now()],
        )? > 0)
    }
}
