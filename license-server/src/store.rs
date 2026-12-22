//! The license database: PostgreSQL (via `DATABASE_URL`, e.g. Neon or Supabase on Render Free)
//! or local SQLite (when `DATABASE_URL` is unset).
//! Plaintext keys are never written here: only `keys::hash`.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::{path::Path, sync::Mutex};

pub struct SqliteStore(Mutex<Connection>);

pub enum Store {
    Sqlite(SqliteStore),
    Postgres(crate::pg::PgStore),
}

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
/// Default window for the "Expiring soon" filter and dashboard tile.
pub const EXPIRING_DAYS_DEFAULT: i64 = 30;

/// When a license of this plan, first used at `used_at`, ends. None: never.
pub(crate) fn ends(plan: &str, expires_at: Option<i64>, used_at: i64) -> Option<i64> {
    (plan == "1year").then(|| expires_at.unwrap_or(used_at + YEAR_SECS))
}

pub(crate) fn lid_of(key_id: i64) -> String {
    format!("lic_{key_id}")
}
pub(crate) fn key_id_of(lid: &str) -> Option<i64> {
    lid.strip_prefix("lic_")?.parse().ok()
}

impl SqliteStore {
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
             CREATE INDEX IF NOT EXISTS req_status ON key_requests(status, id);
             CREATE TABLE IF NOT EXISTS payments(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               at INTEGER NOT NULL,
               key_id INTEGER REFERENCES license_keys(id),
               kind TEXT NOT NULL,                          -- sale | renewal | refund
               amount INTEGER NOT NULL,                     -- BDT (tk); negative for refund
               method TEXT NOT NULL,                        -- bkash | nagad | rocket | whatsapp | manual | other
               plan TEXT NOT NULL,                          -- 1year | lifetime | other
               note TEXT);
             CREATE INDEX IF NOT EXISTS pay_at ON payments(at);
             CREATE INDEX IF NOT EXISTS pay_key ON payments(key_id);
             CREATE TABLE IF NOT EXISTS admin_sessions(
               token_hash TEXT PRIMARY KEY,
               admin_hash TEXT NOT NULL,
               expires_at INTEGER NOT NULL);",
        )?;
        // added with the 1-year plan: databases from before get the column
        let has: bool = c.prepare("SELECT 1 FROM pragma_table_info('license_keys') WHERE name='expires_at'")?.exists([])?;
        if !has {
            c.execute_batch("ALTER TABLE license_keys ADD COLUMN expires_at INTEGER")?;
        }
        // persist client app_ver on activations and trials: migrate existing DBs cleanly
        let has_act_ver: bool = c.prepare("SELECT 1 FROM pragma_table_info('activations') WHERE name='app_ver'")?.exists([])?;
        if !has_act_ver {
            c.execute_batch("ALTER TABLE activations ADD COLUMN app_ver TEXT")?;
        }
        let has_trial_ver: bool = c.prepare("SELECT 1 FROM pragma_table_info('trials') WHERE name='app_ver'")?.exists([])?;
        if !has_trial_ver {
            c.execute_batch("ALTER TABLE trials ADD COLUMN app_ver TEXT")?;
        }
        // Backfill already-fulfilled key requests once into the payments ledger (idempotent).
        c.execute_batch(
            "INSERT INTO payments(at, key_id, kind, amount, method, plan, note)
             SELECT COALESCE(r.handled_at, r.at), r.key_id, 'sale', 100, r.payment, '1year', r.trx_id
             FROM key_requests r
             WHERE r.status='done' AND r.key_id IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.key_id=r.key_id AND p.kind='sale');",
        )?;
        Ok(SqliteStore(Mutex::new(c)))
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
    pub fn trial(&self, device: &str, claimed_start: Option<i64>, app_ver: Option<&str>) -> Result<(i64, i64)> {
        let c = self.c();
        if let Some(t) = c
            .query_row("SELECT started_at, expires_at FROM trials WHERE device_hash=?1", [device], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
        {
            if let Some(ver) = app_ver {
                let _ = c.execute("UPDATE trials SET app_ver=?2 WHERE device_hash=?1", params![device, ver]);
            }
            return Ok(t);
        }
        let n = now();
        let started = claimed_start.filter(|&s| s > 0).map_or(n, |s| s.min(n));
        let expires = started + TRIAL_SECS;
        c.execute(
            "INSERT INTO trials(device_hash, started_at, expires_at, app_ver) VALUES(?1,?2,?3,?4)",
            params![device, started, expires, app_ver],
        )?;
        Ok((started, expires))
    }

    pub fn activate(&self, hash: &[u8], device: &str, app_ver: Option<&str>) -> Result<(Activation, Option<i64>)> {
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
            if let Some(ver) = app_ver {
                tx.execute("UPDATE activations SET app_ver=?3 WHERE key_id=?1 AND device_hash=?2", params![id, device, ver])?;
                tx.commit()?;
            }
            return Ok((Activation::Ok { lid: lid_of(id), plan, expires }, Some(id)));
        }
        let active: i64 =
            tx.query_row("SELECT COUNT(*) FROM activations WHERE key_id=?1 AND deactivated_at IS NULL", [id], |r| r.get(0))?;
        if active >= max_devices {
            return Ok((Activation::AlreadyUsed, Some(id)));
        }
        tx.execute(
            "INSERT INTO activations(key_id, device_hash, activated_at, app_ver) VALUES(?1,?2,?3,?4)
             ON CONFLICT(key_id, device_hash) DO UPDATE SET activated_at=?3, deactivated_at=NULL, app_ver=COALESCE(?4, app_ver)",
            params![id, device, n, app_ver],
        )?;
        tx.execute("UPDATE license_keys SET status='used', used_at=COALESCE(used_at, ?2), expires_at=?3 WHERE id=?1", params![id, n, expires])?;
        tx.commit()?;
        Ok((Activation::Ok { lid: lid_of(id), plan, expires }, Some(id)))
    }

    /// The plan and its end, if this license is still on this device (not revoked, not deactivated).
    /// An expired 1-year license still answers, with its end in the past, so the app can say
    /// "renew" rather than "turned off", and unlocks by itself once it is renewed.
    pub fn refresh(&self, lid: &str, device: &str, app_ver: Option<&str>) -> Result<Option<(String, Option<i64>)>> {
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
            c.execute(
                "UPDATE activations SET last_refresh=?3, app_ver=COALESCE(?4, app_ver) WHERE key_id=?1 AND device_hash=?2",
                params![id, device, now(), app_ver],
            )?;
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
    pub free: i64,
    pub expiring: i64,
    pub expiring_days: i64,
    pub revoked: i64,
    pub expired: i64,
    pub trials_running: i64,
}

#[derive(serde::Serialize)]
pub struct AppVersionCount {
    pub version: String,
    pub active_pcs: i64,
    pub trials: i64,
    pub total: i64,
}

pub struct NewPayment<'a> {
    pub key_id: Option<i64>,
    pub kind: &'a str,
    pub amount: i64,
    pub method: &'a str,
    pub plan: &'a str,
    pub note: Option<&'a str>,
}

#[derive(serde::Serialize)]
pub struct PaymentRow {
    pub id: i64,
    pub at: i64,
    pub key_id: Option<i64>,
    pub lid: Option<String>,
    pub order_ref: Option<String>,
    pub kind: String,
    pub amount: i64,
    pub method: String,
    pub plan: String,
    pub note: Option<String>,
}

#[derive(serde::Serialize)]
pub struct RevenueSummary {
    pub total_bdt: i64,
    pub this_month_bdt: i64,
    pub last_30d_bdt: i64,
    pub sales_bdt: i64,
    pub renewals_bdt: i64,
    pub refunds_bdt: i64,
    pub sales_count: i64,
    pub renewals_count: i64,
    pub refunds_count: i64,
    pub unlogged_paid_keys: i64,
}

#[derive(serde::Serialize)]
pub struct MonthPoint {
    pub month: String,
    pub amount_bdt: i64,
    pub sales_bdt: i64,
    pub renewals_bdt: i64,
    pub count: i64,
}

#[derive(serde::Serialize)]
pub struct MethodRevenue {
    pub method: String,
    pub amount_bdt: i64,
    pub count: i64,
}

#[derive(serde::Serialize)]
pub struct FunnelStats {
    pub trials_total: i64,
    pub trials_running: i64,
    pub trials_converted: i64,
    pub trials_expired_unconverted: i64,
    pub direct_paid_devices: i64,
    pub activations_7d: i64,
    pub activations_30d: i64,
}

#[derive(serde::Serialize)]
pub struct ExpiringCounts {
    pub days_7: i64,
    pub days_14: i64,
    pub days_30: i64,
    pub days_60: i64,
    pub expired: i64,
}

pub struct LicenseFilter<'a> {
    pub status: &'a str,
    pub q: &'a str,
    pub app_ver: Option<&'a str>,
    pub expiring_days: i64,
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
    pub app_ver: Option<String>,
}

#[derive(serde::Serialize)]
pub struct ActivationRow {
    pub device_hash: String,
    pub activated_at: i64,
    pub last_refresh: Option<i64>,
    pub deactivated_at: Option<i64>,
    pub app_ver: Option<String>,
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
    k.key_hash, k.expires_at,
    (SELECT a.app_ver FROM activations a WHERE a.key_id=k.id AND a.app_ver IS NOT NULL AND a.app_ver!=''
     ORDER BY a.deactivated_at IS NOT NULL, CASE WHEN COALESCE(a.last_refresh, 0) > a.activated_at THEN a.last_refresh ELSE a.activated_at END DESC, a.id DESC LIMIT 1) AS app_ver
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
        app_ver: r.get(11)?,
    })
}

fn audit_row(r: &rusqlite::Row) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow { at: r.get(0)?, event: r.get(1)?, key_id: r.get(2)?, device_hash: r.get(3)?, ip_hash: r.get(4)? })
}

impl SqliteStore {
    pub fn totals(&self, expiring_days: i64) -> Result<Totals> {
        let c = self.c();
        let now_ts = now();
        let days = expiring_days.clamp(1, 365);
        let soon_ts = now_ts + days * 86400;
        let trials_running: i64 = c.query_row(
            "SELECT COUNT(*) FROM trials t WHERE t.expires_at > ?1
             AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)",
            [now_ts],
            |r| r.get(0),
        )?;
        Ok(Totals {
            keys: c.query_row("SELECT COUNT(*) FROM license_keys", [], |r| r.get(0))?,
            active: c.query_row(
                "SELECT COUNT(*) FROM license_keys k WHERE k.status='used' AND (k.expires_at IS NULL OR k.expires_at > ?1)
                 AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)",
                [now_ts],
                |r| r.get(0),
            )?,
            unused: c.query_row("SELECT COUNT(*) FROM license_keys WHERE status='unused'", [], |r| r.get(0))?,
            free: c.query_row(
                "SELECT COUNT(*) FROM license_keys k WHERE k.status='used' AND (k.expires_at IS NULL OR k.expires_at > ?1)
                 AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)",
                [now_ts],
                |r| r.get(0),
            )?,
            expiring: c.query_row(
                "SELECT COUNT(*) FROM license_keys k WHERE k.status!='revoked' AND k.expires_at IS NOT NULL
                 AND k.expires_at > ?1 AND k.expires_at <= ?2",
                params![now_ts, soon_ts],
                |r| r.get(0),
            )?,
            expiring_days: days,
            revoked: c.query_row("SELECT COUNT(*) FROM license_keys WHERE status='revoked'", [], |r| r.get(0))?,
            expired: c.query_row(
                "SELECT COUNT(*) FROM license_keys WHERE status='used' AND expires_at IS NOT NULL AND expires_at <= ?1",
                [now_ts],
                |r| r.get(0),
            )?,
            trials_running,
        })
    }

    /// Live distribution of persisted client versions across active PCs and running trials.
    pub fn app_versions(&self) -> Result<Vec<AppVersionCount>> {
        let c = self.c();
        let now_ts = now();
        let mut st = c.prepare(
            "SELECT ver, SUM(active_pc) AS active_pcs, SUM(trial_pc) AS trials
             FROM (
               SELECT COALESCE(NULLIF(a.app_ver, ''), 'unknown') AS ver, 1 AS active_pc, 0 AS trial_pc
               FROM activations a
               JOIN license_keys k ON k.id = a.key_id
               WHERE a.deactivated_at IS NULL
                 AND k.status != 'revoked'
                 AND (k.expires_at IS NULL OR k.expires_at > ?1)
               UNION ALL
               SELECT COALESCE(NULLIF(t.app_ver, ''), 'unknown') AS ver, 0 AS active_pc, 1 AS trial_pc
               FROM trials t
               WHERE t.expires_at > ?1
                 AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)
             )
             GROUP BY ver
             ORDER BY (SUM(active_pc) + SUM(trial_pc)) DESC, ver DESC",
        )?;
        let rows = st
            .query_map([now_ts], |r| {
                let active_pcs: i64 = r.get(1)?;
                let trials: i64 = r.get(2)?;
                Ok(AppVersionCount { version: r.get(0)?, active_pcs, trials, total: active_pcs + trials })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn license_where(f: &LicenseFilter<'_>) -> (String, String, Vec<rusqlite::types::Value>) {
        let now_ts = now();
        let days = f.expiring_days.clamp(1, 365);
        let soon_ts = now_ts + days * 86400;
        let mut wh = vec!["1=1".to_string()];
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        match f.status {
            "expired" => {
                wh.push("k.status='used' AND k.expires_at IS NOT NULL AND k.expires_at <= ?".into());
                args.push(now_ts.into());
            }
            "expiring" => {
                wh.push("k.status!='revoked' AND k.expires_at IS NOT NULL AND k.expires_at > ? AND k.expires_at <= ?".into());
                args.push(now_ts.into());
                args.push(soon_ts.into());
            }
            "active" => {
                wh.push("k.status='used' AND (k.expires_at IS NULL OR k.expires_at > ?) AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)".into());
                args.push(now_ts.into());
            }
            "free" => {
                wh.push("k.status='used' AND (k.expires_at IS NULL OR k.expires_at > ?) AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)".into());
                args.push(now_ts.into());
            }
            "unused" => wh.push("k.status='unused'".into()),
            "revoked" => wh.push("k.status='revoked'".into()),
            _ => {}
        }
        let q = f.q.trim();
        if !q.is_empty() {
            let id_q = q.strip_prefix("lic_").unwrap_or(q).parse::<i64>().ok();
            let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            wh.push("(k.order_ref LIKE ? ESCAPE '\\' OR k.id = ?)".into());
            args.push(like.into());
            args.push(id_q.unwrap_or(-1).into());
        }
        if let Some(ver) = f.app_ver.map(str::trim).filter(|s| !s.is_empty()) {
            if ver == "unknown" {
                wh.push("EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL AND (a.app_ver IS NULL OR a.app_ver=''))".into());
            } else {
                wh.push("EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL AND a.app_ver = ?)".into());
                args.push(ver.to_string().into());
            }
        }
        let order = if f.status == "expiring" { "ORDER BY k.expires_at ASC, k.id DESC" } else { "ORDER BY k.id DESC" };
        (wh.join(" AND "), order.to_string(), args)
    }

    /// One page of licenses, newest first (or soonest-expiring first for `expiring`).
    /// `status`: all | active | expiring | free | unused | expired | revoked.
    /// `q` matches the order text, or a license id written as 1243 or lic_1243.
    pub fn licenses(&self, f: &LicenseFilter<'_>, limit: i64, offset: i64) -> Result<(Vec<LicenseRow>, i64)> {
        let (wsql, order, args) = Self::license_where(f);
        let c = self.c();
        let total: i64 = c.query_row(&format!("SELECT COUNT(*) FROM license_keys k WHERE {wsql}"), rusqlite::params_from_iter(args.iter()), |r| r.get(0))?;
        let sql = format!("{LICENSE_SELECT} WHERE {wsql} {order} LIMIT {} OFFSET {}", limit.clamp(1, 500), offset.max(0));
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(args.iter()), license_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((rows, total))
    }

    /// All matching licenses without pagination cap, for full CSV export.
    pub fn licenses_export(&self, f: &LicenseFilter<'_>) -> Result<Vec<LicenseRow>> {
        let (wsql, order, args) = Self::license_where(f);
        let c = self.c();
        let sql = format!("{LICENSE_SELECT} WHERE {wsql} {order}");
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(args.iter()), license_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn license(&self, id: i64) -> Result<Option<LicenseRow>> {
        Ok(self.c().query_row(&format!("{LICENSE_SELECT} WHERE k.id=?1"), [id], license_row).optional()?)
    }

    /// Finds a license by its HMAC-SHA256 hash (for plaintext key support lookup).
    pub fn license_by_hash(&self, hash: &[u8]) -> Result<Option<LicenseRow>> {
        Ok(self.c().query_row(&format!("{LICENSE_SELECT} WHERE k.key_hash=?1"), [hash], license_row).optional()?)
    }

    pub fn activations_of(&self, id: i64) -> Result<Vec<ActivationRow>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT device_hash, activated_at, last_refresh, deactivated_at, app_ver FROM activations WHERE key_id=?1
             ORDER BY deactivated_at IS NOT NULL, activated_at DESC",
        )?;
        let v = st
            .query_map([id], |r| {
                Ok(ActivationRow {
                    device_hash: r.get(0)?,
                    activated_at: r.get(1)?,
                    last_refresh: r.get(2)?,
                    deactivated_at: r.get(3)?,
                    app_ver: r.get(4)?,
                })
            })?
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
        self.audit_log_inner(events, Some(limit.clamp(1, 1000)))
    }

    /// All matching audit entries without row cap, for full CSV export.
    pub fn audit_log_export(&self, events: &[&str]) -> Result<Vec<AuditRow>> {
        self.audit_log_inner(events, None)
    }

    fn audit_log_inner(&self, events: &[&str], limit: Option<i64>) -> Result<Vec<AuditRow>> {
        let c = self.c();
        let filter = if events.is_empty() {
            String::new()
        } else {
            format!("WHERE event IN ({})", events.iter().map(|_| "?").collect::<Vec<_>>().join(","))
        };
        let lim = limit.map(|n| format!(" LIMIT {n}")).unwrap_or_default();
        let mut st = c.prepare(&format!("SELECT at, event, key_id, device_hash, ip_hash FROM audit_log {filter} ORDER BY id DESC{lim}"))?;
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

    // ---------- payments ledger, revenue analytics, conversion funnel & expiring counts ----------

    pub fn add_payment(&self, p: &NewPayment<'_>) -> Result<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO payments(at, key_id, kind, amount, method, plan, note) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![now(), p.key_id, p.kind, p.amount, p.method, p.plan, p.note],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn delete_payment(&self, id: i64) -> Result<bool> {
        Ok(self.c().execute("DELETE FROM payments WHERE id=?1", [id])? > 0)
    }

    pub fn payments(&self, limit: Option<i64>) -> Result<Vec<PaymentRow>> {
        let c = self.c();
        let lim = limit.map(|n| format!(" LIMIT {}", n.clamp(1, 500))).unwrap_or_default();
        let sql = format!(
            "SELECT p.id, p.at, p.key_id, k.order_ref, p.kind, p.amount, p.method, p.plan, p.note
             FROM payments p LEFT JOIN license_keys k ON k.id=p.key_id
             ORDER BY p.id DESC{lim}"
        );
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map([], |r| {
                let key_id: Option<i64> = r.get(2)?;
                Ok(PaymentRow {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    key_id,
                    lid: key_id.map(lid_of),
                    order_ref: r.get(3)?,
                    kind: r.get(4)?,
                    amount: r.get(5)?,
                    method: r.get(6)?,
                    plan: r.get(7)?,
                    note: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn payments_of(&self, key_id: i64) -> Result<Vec<PaymentRow>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT p.id, p.at, p.key_id, k.order_ref, p.kind, p.amount, p.method, p.plan, p.note
             FROM payments p LEFT JOIN license_keys k ON k.id=p.key_id
             WHERE p.key_id=?1 ORDER BY p.id DESC",
        )?;
        let rows = st
            .query_map([key_id], |r| {
                let kid: Option<i64> = r.get(2)?;
                Ok(PaymentRow {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    key_id: kid,
                    lid: kid.map(lid_of),
                    order_ref: r.get(3)?,
                    kind: r.get(4)?,
                    amount: r.get(5)?,
                    method: r.get(6)?,
                    plan: r.get(7)?,
                    note: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn revenue_summary(&self) -> Result<RevenueSummary> {
        let c = self.c();
        let now_ts = now();
        let month_start: i64 = c.query_row(
            "SELECT CAST(strftime('%s', strftime('%Y-%m-01', ?1, 'unixepoch')) AS INTEGER)",
            [now_ts],
            |r| r.get(0),
        )?;
        let last_30d = now_ts - 30 * 86400;
        let (total_bdt, this_month_bdt, last_30d_bdt, sales_bdt, renewals_bdt, refunds_bdt, sales_count, renewals_count, refunds_count) = c.query_row(
            "SELECT
               COALESCE(SUM(amount), 0),
               COALESCE(SUM(CASE WHEN at >= ?1 THEN amount ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN at >= ?2 THEN amount ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN kind='sale' THEN amount ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN kind='renewal' THEN amount ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN kind='refund' THEN amount ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN kind='sale' THEN 1 ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN kind='renewal' THEN 1 ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN kind='refund' THEN 1 ELSE 0 END), 0)
             FROM payments",
            params![month_start, last_30d],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
        )?;
        let unlogged_paid_keys: i64 = c.query_row(
            "SELECT COUNT(*) FROM license_keys k
             WHERE k.status!='revoked' AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.key_id=k.id)",
            [],
            |r| r.get(0),
        )?;
        Ok(RevenueSummary {
            total_bdt,
            this_month_bdt,
            last_30d_bdt,
            sales_bdt,
            renewals_bdt,
            refunds_bdt,
            sales_count,
            renewals_count,
            refunds_count,
            unlogged_paid_keys,
        })
    }

    /// Monthly net revenue for the last `months` calendar months (UTC), oldest first.
    pub fn revenue_by_month(&self, months: i64) -> Result<Vec<MonthPoint>> {
        let c = self.c();
        let now_ts = now();
        let n = months.clamp(1, 24);
        let mut st = c.prepare(
            "WITH RECURSIVE months(i, ym) AS (
               SELECT 0, strftime('%Y-%m', ?1, 'unixepoch', 'start of month')
               UNION ALL
               SELECT i + 1, strftime('%Y-%m', ?1, 'unixepoch', 'start of month', printf('-%d months', i + 1))
               FROM months WHERE i + 1 < ?2
             )
             SELECT m.ym,
               COALESCE(SUM(p.amount), 0),
               COALESCE(SUM(CASE WHEN p.kind='sale' THEN p.amount ELSE 0 END), 0),
               COALESCE(SUM(CASE WHEN p.kind='renewal' THEN p.amount ELSE 0 END), 0),
               COUNT(p.id)
             FROM months m
             LEFT JOIN payments p ON strftime('%Y-%m', p.at, 'unixepoch') = m.ym
             GROUP BY m.ym
             ORDER BY m.ym ASC",
        )?;
        let rows = st
            .query_map(params![now_ts, n], |r| {
                Ok(MonthPoint { month: r.get(0)?, amount_bdt: r.get(1)?, sales_bdt: r.get(2)?, renewals_bdt: r.get(3)?, count: r.get(4)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn revenue_by_method(&self) -> Result<Vec<MethodRevenue>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT method, COALESCE(SUM(amount), 0) AS total, COUNT(*) AS cnt
             FROM payments
             GROUP BY method
             ORDER BY total DESC, cnt DESC",
        )?;
        let rows = st
            .query_map([], |r| Ok(MethodRevenue { method: r.get(0)?, amount_bdt: r.get(1)?, count: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn funnel(&self) -> Result<FunnelStats> {
        let c = self.c();
        let now_ts = now();
        Ok(FunnelStats {
            trials_total: c.query_row("SELECT COUNT(*) FROM trials", [], |r| r.get(0))?,
            trials_running: c.query_row(
                "SELECT COUNT(*) FROM trials t WHERE t.expires_at > ?1
                 AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)",
                [now_ts],
                |r| r.get(0),
            )?,
            trials_converted: c.query_row(
                "SELECT COUNT(*) FROM trials t WHERE EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash)",
                [],
                |r| r.get(0),
            )?,
            trials_expired_unconverted: c.query_row(
                "SELECT COUNT(*) FROM trials t WHERE t.expires_at <= ?1
                 AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash)",
                [now_ts],
                |r| r.get(0),
            )?,
            direct_paid_devices: c.query_row(
                "SELECT COUNT(DISTINCT a.device_hash) FROM activations a
                 WHERE NOT EXISTS (SELECT 1 FROM trials t WHERE t.device_hash=a.device_hash)",
                [],
                |r| r.get(0),
            )?,
            activations_7d: c.query_row("SELECT COUNT(*) FROM audit_log WHERE event='activate_ok' AND at>=?1", [now_ts - 7 * 86400], |r| r.get(0))?,
            activations_30d: c.query_row("SELECT COUNT(*) FROM audit_log WHERE event='activate_ok' AND at>=?1", [now_ts - 30 * 86400], |r| r.get(0))?,
        })
    }

    pub fn expiring_counts(&self) -> Result<ExpiringCounts> {
        let c = self.c();
        let now_ts = now();
        let in_days = |d: i64| -> Result<i64> {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM license_keys k WHERE k.status!='revoked' AND k.expires_at IS NOT NULL
                 AND k.expires_at > ?1 AND k.expires_at <= ?2",
                params![now_ts, now_ts + d * 86400],
                |r| r.get(0),
            )?)
        };
        Ok(ExpiringCounts {
            days_7: in_days(7)?,
            days_14: in_days(14)?,
            days_30: in_days(30)?,
            days_60: in_days(60)?,
            expired: c.query_row(
                "SELECT COUNT(*) FROM license_keys WHERE status='used' AND expires_at IS NOT NULL AND expires_at <= ?1",
                [now_ts],
                |r| r.get(0),
            )?,
        })
    }

    pub fn session_create(&self, token_hash: &str, admin_hash: &str, expires_at: i64) -> Result<()> {
        let c = self.c();
        let _ = c.execute("DELETE FROM admin_sessions WHERE expires_at <= ?1", [now()]);
        c.execute(
            "INSERT INTO admin_sessions(token_hash, admin_hash, expires_at) VALUES(?1,?2,?3)
             ON CONFLICT(token_hash) DO UPDATE SET admin_hash=?2, expires_at=?3",
            params![token_hash, admin_hash, expires_at],
        )?;
        Ok(())
    }

    pub fn session_valid(&self, token_hash: &str, admin_hash: &str) -> Result<bool> {
        let exp: Option<i64> = self
            .c()
            .query_row(
                "SELECT expires_at FROM admin_sessions WHERE token_hash=?1 AND admin_hash=?2",
                params![token_hash, admin_hash],
                |r| r.get(0),
            )
            .optional()?;
        Ok(exp.is_some_and(|e| e > now()))
    }

    pub fn session_delete(&self, token_hash: &str) -> Result<()> {
        self.c().execute("DELETE FROM admin_sessions WHERE token_hash=?1", [token_hash])?;
        Ok(())
    }
}

impl Store {
    /// Connects to PostgreSQL when `DATABASE_URL` is set (`postgres://` or `postgresql://`),
    /// or falls back to local SQLite (`HAUL_LICENSE_DB`, default `license.db`).
    pub async fn connect() -> Result<Self> {
        if let Ok(url) = std::env::var("DATABASE_URL") {
            let url = url.trim();
            if !url.is_empty() {
                if url.starts_with("postgres://") || url.starts_with("postgresql://") {
                    return Self::open_postgres(url).await;
                }
                anyhow::bail!("DATABASE_URL must start with postgres:// or postgresql://");
            }
        }
        let path = std::env::var("HAUL_LICENSE_DB").unwrap_or_else(|_| "license.db".into());
        Self::open(Path::new(&path))
    }

    pub fn open(path: &Path) -> Result<Self> {
        Ok(Store::Sqlite(SqliteStore::open(path)?))
    }

    pub async fn open_postgres(url: &str) -> Result<Self> {
        Ok(Store::Postgres(crate::pg::PgStore::open(url).await?))
    }

    pub fn backend(&self) -> &'static str {
        match self {
            Store::Sqlite(_) => "sqlite",
            Store::Postgres(_) => "postgres",
        }
    }

    pub fn key_id_of(lid: &str) -> Option<i64> {
        key_id_of(lid)
    }

    pub async fn insert_key(&self, hash: &[u8], plan: &str, max_devices: i64, order_ref: Option<&str>) -> Result<i64> {
        match self {
            Store::Sqlite(s) => s.insert_key(hash, plan, max_devices, order_ref),
            Store::Postgres(p) => p.insert_key(hash, plan, max_devices, order_ref).await,
        }
    }

    pub async fn trial(&self, device: &str, claimed_start: Option<i64>, app_ver: Option<&str>) -> Result<(i64, i64)> {
        match self {
            Store::Sqlite(s) => s.trial(device, claimed_start, app_ver),
            Store::Postgres(p) => p.trial(device, claimed_start, app_ver).await,
        }
    }

    pub async fn activate(&self, hash: &[u8], device: &str, app_ver: Option<&str>) -> Result<(Activation, Option<i64>)> {
        match self {
            Store::Sqlite(s) => s.activate(hash, device, app_ver),
            Store::Postgres(p) => p.activate(hash, device, app_ver).await,
        }
    }

    pub async fn refresh(&self, lid: &str, device: &str, app_ver: Option<&str>) -> Result<Option<(String, Option<i64>)>> {
        match self {
            Store::Sqlite(s) => s.refresh(lid, device, app_ver),
            Store::Postgres(p) => p.refresh(lid, device, app_ver).await,
        }
    }

    pub async fn deactivate(&self, lid: &str, device: &str) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.deactivate(lid, device),
            Store::Postgres(p) => p.deactivate(lid, device).await,
        }
    }

    pub async fn revoke(&self, hash: &[u8]) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.revoke(hash),
            Store::Postgres(p) => p.revoke(hash).await,
        }
    }

    pub async fn reset(&self, hash: &[u8]) -> Result<usize> {
        match self {
            Store::Sqlite(s) => s.reset(hash),
            Store::Postgres(p) => p.reset(hash).await,
        }
    }

    pub async fn audit(&self, event: &str, key_id: Option<i64>, device: Option<&str>, ip_hash: &str) {
        match self {
            Store::Sqlite(s) => s.audit(event, key_id, device, ip_hash),
            Store::Postgres(p) => p.audit(event, key_id, device, ip_hash).await,
        }
    }

    pub async fn device_fails(&self, device: &str, since: i64) -> i64 {
        match self {
            Store::Sqlite(s) => s.device_fails(device, since),
            Store::Postgres(p) => p.device_fails(device, since).await,
        }
    }

    pub async fn all_fails(&self, since: i64) -> i64 {
        match self {
            Store::Sqlite(s) => s.all_fails(since),
            Store::Postgres(p) => p.all_fails(since).await,
        }
    }

    pub async fn totals(&self, expiring_days: i64) -> Result<Totals> {
        match self {
            Store::Sqlite(s) => s.totals(expiring_days),
            Store::Postgres(p) => p.totals(expiring_days).await,
        }
    }

    pub async fn app_versions(&self) -> Result<Vec<AppVersionCount>> {
        match self {
            Store::Sqlite(s) => s.app_versions(),
            Store::Postgres(p) => p.app_versions().await,
        }
    }

    pub async fn licenses(&self, f: &LicenseFilter<'_>, limit: i64, offset: i64) -> Result<(Vec<LicenseRow>, i64)> {
        match self {
            Store::Sqlite(s) => s.licenses(f, limit, offset),
            Store::Postgres(p) => p.licenses(f, limit, offset).await,
        }
    }

    pub async fn licenses_export(&self, f: &LicenseFilter<'_>) -> Result<Vec<LicenseRow>> {
        match self {
            Store::Sqlite(s) => s.licenses_export(f),
            Store::Postgres(p) => p.licenses_export(f).await,
        }
    }

    pub async fn license(&self, id: i64) -> Result<Option<LicenseRow>> {
        match self {
            Store::Sqlite(s) => s.license(id),
            Store::Postgres(p) => p.license(id).await,
        }
    }

    pub async fn license_by_hash(&self, hash: &[u8]) -> Result<Option<LicenseRow>> {
        match self {
            Store::Sqlite(s) => s.license_by_hash(hash),
            Store::Postgres(p) => p.license_by_hash(hash).await,
        }
    }

    pub async fn activations_of(&self, id: i64) -> Result<Vec<ActivationRow>> {
        match self {
            Store::Sqlite(s) => s.activations_of(id),
            Store::Postgres(p) => p.activations_of(id).await,
        }
    }

    pub async fn history_of(&self, id: i64, limit: i64) -> Result<Vec<AuditRow>> {
        match self {
            Store::Sqlite(s) => s.history_of(id, limit),
            Store::Postgres(p) => p.history_of(id, limit).await,
        }
    }

    pub async fn audit_log(&self, events: &[&str], limit: i64) -> Result<Vec<AuditRow>> {
        match self {
            Store::Sqlite(s) => s.audit_log(events, limit),
            Store::Postgres(p) => p.audit_log(events, limit).await,
        }
    }

    pub async fn audit_log_export(&self, events: &[&str]) -> Result<Vec<AuditRow>> {
        match self {
            Store::Sqlite(s) => s.audit_log_export(events),
            Store::Postgres(p) => p.audit_log_export(events).await,
        }
    }

    pub async fn count_event(&self, event: &str, since: i64) -> i64 {
        match self {
            Store::Sqlite(s) => s.count_event(event, since),
            Store::Postgres(p) => p.count_event(event, since).await,
        }
    }

    pub async fn fails_by_hour(&self) -> Result<Vec<i64>> {
        match self {
            Store::Sqlite(s) => s.fails_by_hour(),
            Store::Postgres(p) => p.fails_by_hour().await,
        }
    }

    pub async fn blocked_devices(&self, limit: i64) -> i64 {
        match self {
            Store::Sqlite(s) => s.blocked_devices(limit),
            Store::Postgres(p) => p.blocked_devices(limit).await,
        }
    }

    pub async fn revoke_id(&self, id: i64) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.revoke_id(id),
            Store::Postgres(p) => p.revoke_id(id).await,
        }
    }

    pub async fn reset_id(&self, id: i64) -> Result<usize> {
        match self {
            Store::Sqlite(s) => s.reset_id(id),
            Store::Postgres(p) => p.reset_id(id).await,
        }
    }

    pub async fn renew_id(&self, id: i64) -> Result<Option<i64>> {
        match self {
            Store::Sqlite(s) => s.renew_id(id),
            Store::Postgres(p) => p.renew_id(id).await,
        }
    }

    pub async fn set_expires(&self, id: i64, expires_at: Option<i64>) -> Result<()> {
        match self {
            Store::Sqlite(s) => s.set_expires(id, expires_at),
            Store::Postgres(p) => p.set_expires(id, expires_at).await,
        }
    }

    pub async fn add_request(&self, r: &NewRequest) -> Result<i64> {
        match self {
            Store::Sqlite(s) => s.add_request(r),
            Store::Postgres(p) => p.add_request(r).await,
        }
    }

    pub async fn requests_from(&self, device: &str, since: i64) -> i64 {
        match self {
            Store::Sqlite(s) => s.requests_from(device, since),
            Store::Postgres(p) => p.requests_from(device, since).await,
        }
    }

    pub async fn trx_seen(&self, trx_id: &str) -> bool {
        match self {
            Store::Sqlite(s) => s.trx_seen(trx_id),
            Store::Postgres(p) => p.trx_seen(trx_id).await,
        }
    }

    pub async fn requests(&self, status: &str, limit: i64) -> Result<Vec<RequestRow>> {
        match self {
            Store::Sqlite(s) => s.requests(status, limit),
            Store::Postgres(p) => p.requests(status, limit).await,
        }
    }

    pub async fn request(&self, id: i64) -> Result<Option<RequestRow>> {
        match self {
            Store::Sqlite(s) => s.request(id),
            Store::Postgres(p) => p.request(id).await,
        }
    }

    pub async fn count_requests(&self, status: &str) -> i64 {
        match self {
            Store::Sqlite(s) => s.count_requests(status),
            Store::Postgres(p) => p.count_requests(status).await,
        }
    }

    pub async fn close_request(&self, id: i64, status: &str, key_id: Option<i64>) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.close_request(id, status, key_id),
            Store::Postgres(p) => p.close_request(id, status, key_id).await,
        }
    }

    pub async fn set_request_key(&self, id: i64, key_id: i64) -> Result<()> {
        match self {
            Store::Sqlite(s) => s.set_request_key(id, key_id),
            Store::Postgres(p) => p.set_request_key(id, key_id).await,
        }
    }

    pub async fn reopen_after_failure(&self, id: i64) -> Result<()> {
        match self {
            Store::Sqlite(s) => s.reopen_after_failure(id),
            Store::Postgres(p) => p.reopen_after_failure(id).await,
        }
    }

    pub async fn reopen_request(&self, id: i64) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.reopen_request(id),
            Store::Postgres(p) => p.reopen_request(id).await,
        }
    }

    pub async fn free_device(&self, id: i64, device: &str) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.free_device(id, device),
            Store::Postgres(p) => p.free_device(id, device).await,
        }
    }

    pub async fn add_payment(&self, p: &NewPayment<'_>) -> Result<i64> {
        match self {
            Store::Sqlite(s) => s.add_payment(p),
            Store::Postgres(pg) => pg.add_payment(p).await,
        }
    }

    pub async fn delete_payment(&self, id: i64) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.delete_payment(id),
            Store::Postgres(pg) => pg.delete_payment(id).await,
        }
    }

    pub async fn payments(&self, limit: Option<i64>) -> Result<Vec<PaymentRow>> {
        match self {
            Store::Sqlite(s) => s.payments(limit),
            Store::Postgres(pg) => pg.payments(limit).await,
        }
    }

    pub async fn payments_of(&self, key_id: i64) -> Result<Vec<PaymentRow>> {
        match self {
            Store::Sqlite(s) => s.payments_of(key_id),
            Store::Postgres(pg) => pg.payments_of(key_id).await,
        }
    }

    pub async fn revenue_summary(&self) -> Result<RevenueSummary> {
        match self {
            Store::Sqlite(s) => s.revenue_summary(),
            Store::Postgres(pg) => pg.revenue_summary().await,
        }
    }

    pub async fn revenue_by_month(&self, months: i64) -> Result<Vec<MonthPoint>> {
        match self {
            Store::Sqlite(s) => s.revenue_by_month(months),
            Store::Postgres(pg) => pg.revenue_by_month(months).await,
        }
    }

    pub async fn revenue_by_method(&self) -> Result<Vec<MethodRevenue>> {
        match self {
            Store::Sqlite(s) => s.revenue_by_method(),
            Store::Postgres(pg) => pg.revenue_by_method().await,
        }
    }

    pub async fn funnel(&self) -> Result<FunnelStats> {
        match self {
            Store::Sqlite(s) => s.funnel(),
            Store::Postgres(pg) => pg.funnel().await,
        }
    }

    pub async fn expiring_counts(&self) -> Result<ExpiringCounts> {
        match self {
            Store::Sqlite(s) => s.expiring_counts(),
            Store::Postgres(pg) => pg.expiring_counts().await,
        }
    }

    pub async fn session_create(&self, token_hash: &str, admin_hash: &str, expires_at: i64) -> Result<()> {
        match self {
            Store::Sqlite(s) => s.session_create(token_hash, admin_hash, expires_at),
            Store::Postgres(pg) => pg.session_create(token_hash, admin_hash, expires_at).await,
        }
    }

    pub async fn session_valid(&self, token_hash: &str, admin_hash: &str) -> Result<bool> {
        match self {
            Store::Sqlite(s) => s.session_valid(token_hash, admin_hash),
            Store::Postgres(pg) => pg.session_valid(token_hash, admin_hash).await,
        }
    }

    pub async fn session_delete(&self, token_hash: &str) -> Result<()> {
        match self {
            Store::Sqlite(s) => s.session_delete(token_hash),
            Store::Postgres(pg) => pg.session_delete(token_hash).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_store() -> Store {
        Store::open(Path::new(":memory:")).expect("open in-memory store")
    }

    fn fake_hash(n: u32) -> Vec<u8> {
        let mut h = vec![0u8; 32];
        h[..4].copy_from_slice(&n.to_le_bytes());
        h
    }

    fn fake_dev(ch: char) -> String {
        ch.to_string().repeat(64)
    }

    #[tokio::test]
    async fn export_has_no_500_row_cap() {
        let st = mem_store();
        assert_eq!(st.backend(), "sqlite");
        for i in 0..650u32 {
            st.insert_key(&fake_hash(i), "1year", 1, Some(&format!("order-{i}"))).await.unwrap();
        }
        let f = LicenseFilter { status: "all", q: "", app_ver: None, expiring_days: 30 };
        let (page, total) = st.licenses(&f, 100_000, 0).await.unwrap();
        assert_eq!(total, 650);
        assert_eq!(page.len(), 500, "paginated API still clamps to 500");

        let exported = st.licenses_export(&f).await.unwrap();
        assert_eq!(exported.len(), 650, "CSV export must not cap at 500");

        for i in 0..1200 {
            st.audit("activate_ok", Some(i), None, "test").await;
        }
        assert_eq!(st.audit_log(&[], 5000).await.unwrap().len(), 1000);
        assert_eq!(st.audit_log_export(&[]).await.unwrap().len(), 1200);
    }

    #[tokio::test]
    async fn free_and_expiring_filters_totals_and_sorting() {
        let st = mem_store();
        let n = now();

        // 1. unused
        st.insert_key(&fake_hash(1), "1year", 1, Some("unused")).await.unwrap();
        // 2. active lifetime
        let h2 = fake_hash(2);
        st.insert_key(&h2, "lifetime", 1, Some("active-life")).await.unwrap();
        st.activate(&h2, &fake_dev('a'), Some("0.1.0")).await.unwrap();
        // 3. active 1year expiring in 5 days
        let h3 = fake_hash(3);
        let id3 = st.insert_key(&h3, "1year", 1, Some("exp-5d")).await.unwrap();
        st.activate(&h3, &fake_dev('b'), Some("0.1.0")).await.unwrap();
        st.set_expires(id3, Some(n + 5 * 86400)).await.unwrap();
        // 4. active 1year expiring in 45 days
        let h4 = fake_hash(4);
        let id4 = st.insert_key(&h4, "1year", 1, Some("exp-45d")).await.unwrap();
        st.activate(&h4, &fake_dev('c'), Some("0.2.0")).await.unwrap();
        st.set_expires(id4, Some(n + 45 * 86400)).await.unwrap();
        // 5. free (activated then freed, not expired)
        let h5 = fake_hash(5);
        let id5 = st.insert_key(&h5, "lifetime", 1, Some("freed-key")).await.unwrap();
        st.activate(&h5, &fake_dev('d'), Some("0.1.0")).await.unwrap();
        st.reset_id(id5).await.unwrap();
        // 6. expired
        let h6 = fake_hash(6);
        let id6 = st.insert_key(&h6, "1year", 1, Some("expired-key")).await.unwrap();
        st.activate(&h6, &fake_dev('e'), Some("0.1.0")).await.unwrap();
        st.set_expires(id6, Some(n - 3600)).await.unwrap();
        // 7. revoked
        let h7 = fake_hash(7);
        let id7 = st.insert_key(&h7, "1year", 1, Some("revoked-key")).await.unwrap();
        st.revoke_id(id7).await.unwrap();

        let t30 = st.totals(30).await.unwrap();
        assert_eq!(t30.keys, 7);
        assert_eq!(t30.active, 3);
        assert_eq!(t30.unused, 1);
        assert_eq!(t30.free, 1);
        assert_eq!(t30.expired, 1);
        assert_eq!(t30.revoked, 1);
        assert_eq!(t30.active + t30.unused + t30.free + t30.expired + t30.revoked, t30.keys);
        assert_eq!(t30.expiring, 1);
        assert_eq!(t30.expiring_days, 30);

        let t60 = st.totals(60).await.unwrap();
        assert_eq!(t60.expiring, 2);

        let (free_rows, free_total) = st.licenses(&LicenseFilter { status: "free", q: "", app_ver: None, expiring_days: 30 }, 25, 0).await.unwrap();
        assert_eq!(free_total, 1);
        assert_eq!(free_rows[0].id, id5);
        assert_eq!(free_rows[0].status, "free");

        let (exp60_rows, exp60_total) = st.licenses(&LicenseFilter { status: "expiring", q: "", app_ver: None, expiring_days: 60 }, 25, 0).await.unwrap();
        assert_eq!(exp60_total, 2);
        // Soonest expiring first
        assert_eq!(exp60_rows[0].id, id3);
        assert_eq!(exp60_rows[1].id, id4);
    }

    #[tokio::test]
    async fn persists_app_ver_migrates_and_aggregates() {
        // Create a legacy DB without app_ver columns, then open via Store::open to verify auto-migration.
        let p = std::env::temp_dir().join(format!("haul_test_migrate_{}_{}.db", std::process::id(), now()));
        let _ = std::fs::remove_file(&p);
        {
            let c = Connection::open(&p).unwrap();
            c.execute_batch(
                "CREATE TABLE license_keys(id INTEGER PRIMARY KEY AUTOINCREMENT, key_hash BLOB NOT NULL UNIQUE, status TEXT NOT NULL DEFAULT 'unused', plan TEXT NOT NULL DEFAULT 'lifetime', max_devices INTEGER NOT NULL DEFAULT 1, order_ref TEXT, created_at INTEGER NOT NULL, used_at INTEGER, revoked_at INTEGER);
                 CREATE TABLE activations(id INTEGER PRIMARY KEY AUTOINCREMENT, key_id INTEGER NOT NULL, device_hash TEXT NOT NULL, activated_at INTEGER NOT NULL, last_refresh INTEGER, deactivated_at INTEGER, UNIQUE(key_id, device_hash));
                 CREATE TABLE trials(device_hash TEXT PRIMARY KEY, started_at INTEGER NOT NULL, expires_at INTEGER NOT NULL);",
            ).unwrap();
        }
        let st = Store::open(&p).expect("migration succeeds");

        // Trial version saved & updated on re-check
        st.trial(&fake_dev('1'), None, Some("0.1.0")).await.unwrap();
        st.trial(&fake_dev('1'), None, Some("0.2.0")).await.unwrap();
        // Legacy trial with no app_ver -> counted as unknown
        st.trial(&fake_dev('2'), None, None).await.unwrap();

        // Activation persists app_ver, refresh upgrades it, refresh with None keeps it
        let h1 = fake_hash(10);
        let id1 = st.insert_key(&h1, "lifetime", 1, Some("buyer-1")).await.unwrap();
        st.activate(&h1, &fake_dev('a'), Some("0.1.0")).await.unwrap();
        assert_eq!(st.license(id1).await.unwrap().unwrap().app_ver.as_deref(), Some("0.1.0"));
        assert_eq!(st.activations_of(id1).await.unwrap()[0].app_ver.as_deref(), Some("0.1.0"));

        st.refresh(&format!("lic_{id1}"), &fake_dev('a'), Some("0.2.0")).await.unwrap();
        assert_eq!(st.license(id1).await.unwrap().unwrap().app_ver.as_deref(), Some("0.2.0"));
        st.refresh(&format!("lic_{id1}"), &fake_dev('a'), None).await.unwrap();
        assert_eq!(st.license(id1).await.unwrap().unwrap().app_ver.as_deref(), Some("0.2.0"));

        // Version distribution across active PCs + running trials
        let vers = st.app_versions().await.unwrap();
        let v02 = vers.iter().find(|v| v.version == "0.2.0").expect("0.2.0 present");
        assert_eq!((v02.active_pcs, v02.trials, v02.total), (1, 1, 2));
        let unk = vers.iter().find(|v| v.version == "unknown").expect("unknown present");
        assert_eq!((unk.active_pcs, unk.trials, unk.total), (0, 1, 1));

        // Filter licenses by app_ver
        let (rows, total) = st.licenses(&LicenseFilter { status: "all", q: "", app_ver: Some("0.2.0"), expiring_days: 30 }, 25, 0).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].id, id1);
        let (_, none_total) = st.licenses(&LicenseFilter { status: "all", q: "", app_ver: Some("0.9.9"), expiring_days: 30 }, 25, 0).await.unwrap();
        assert_eq!(none_total, 0);

        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("db-wal"));
        let _ = std::fs::remove_file(p.with_extension("db-shm"));
    }

    #[tokio::test]
    async fn revenue_funnel_expiring_counts_and_hash_lookup() {
        let st = mem_store();
        let n = now();

        let h1 = fake_hash(101);
        let id1 = st.insert_key(&h1, "1year", 1, Some("buyer-a")).await.unwrap();
        let h2 = fake_hash(102);
        let id2 = st.insert_key(&h2, "1year", 1, Some("buyer-b")).await.unwrap();
        let h3 = fake_hash(103);
        let id3 = st.insert_key(&h3, "1year", 1, Some("buyer-c")).await.unwrap();
        let h4 = fake_hash(104);
        let id4 = st.insert_key(&h4, "1year", 1, Some("buyer-d")).await.unwrap();
        let h5 = fake_hash(105);
        st.insert_key(&h5, "lifetime", 1, Some("comp-key")).await.unwrap();

        assert_eq!(st.license_by_hash(&h1).await.unwrap().unwrap().id, id1);
        assert!(st.license_by_hash(&fake_hash(999)).await.unwrap().is_none());

        let dev_conv = fake_dev('a');
        let dev_run = fake_dev('b');
        let dev_exp = fake_dev('c');
        let dev_direct = fake_dev('d');
        st.trial(&dev_conv, None, Some("0.1.0")).await.unwrap();
        st.trial(&dev_run, None, Some("0.1.0")).await.unwrap();
        st.trial(&dev_exp, Some(n - 10 * 86400), Some("0.1.0")).await.unwrap();

        st.activate(&h1, &dev_conv, Some("0.1.0")).await.unwrap();
        st.audit("activate_ok", Some(id1), Some(&dev_conv), "test").await;
        st.set_expires(id1, Some(n + 4 * 86400)).await.unwrap();

        st.activate(&h2, &dev_direct, Some("0.1.0")).await.unwrap();
        st.audit("activate_ok", Some(id2), Some(&dev_direct), "test").await;
        st.set_expires(id2, Some(n + 20 * 86400)).await.unwrap();

        st.activate(&h3, &fake_dev('e'), Some("0.1.0")).await.unwrap();
        st.set_expires(id3, Some(n + 50 * 86400)).await.unwrap();

        st.activate(&h4, &fake_dev('f'), Some("0.1.0")).await.unwrap();
        st.set_expires(id4, Some(n - 86400)).await.unwrap();

        let ec = st.expiring_counts().await.unwrap();
        assert_eq!((ec.days_7, ec.days_14, ec.days_30, ec.days_60, ec.expired), (1, 1, 2, 3, 1));

        let f = st.funnel().await.unwrap();
        assert_eq!(f.trials_total, 3);
        assert_eq!(f.trials_running, 1);
        assert_eq!(f.trials_converted, 1);
        assert_eq!(f.trials_expired_unconverted, 1);
        assert_eq!(f.direct_paid_devices, 3);
        assert_eq!(f.activations_7d, 2);

        let p1 = st.add_payment(&NewPayment { key_id: Some(id1), kind: "sale", amount: 100, method: "bkash", plan: "1year", note: Some("TRX1") }).await.unwrap();
        st.add_payment(&NewPayment { key_id: Some(id1), kind: "renewal", amount: 100, method: "nagad", plan: "1year", note: None }).await.unwrap();
        st.add_payment(&NewPayment { key_id: Some(id2), kind: "sale", amount: 500, method: "whatsapp", plan: "lifetime", note: None }).await.unwrap();
        let pref = st.add_payment(&NewPayment { key_id: Some(id2), kind: "refund", amount: -100, method: "whatsapp", plan: "lifetime", note: Some("partial") }).await.unwrap();

        let rev = st.revenue_summary().await.unwrap();
        assert_eq!(rev.total_bdt, 600);
        assert_eq!(rev.this_month_bdt, 600);
        assert_eq!(rev.sales_bdt, 600);
        assert_eq!(rev.renewals_bdt, 100);
        assert_eq!(rev.refunds_bdt, -100);
        assert_eq!((rev.sales_count, rev.renewals_count, rev.refunds_count), (2, 1, 1));
        assert_eq!(rev.unlogged_paid_keys, 3);

        let months = st.revenue_by_month(6).await.unwrap();
        assert_eq!(months.len(), 6);
        assert_eq!(months.last().unwrap().amount_bdt, 600);
        assert_eq!(months.last().unwrap().count, 4);

        let methods = st.revenue_by_method().await.unwrap();
        assert_eq!(methods[0].method, "whatsapp");
        assert_eq!(methods[0].amount_bdt, 400);

        assert_eq!(st.payments_of(id1).await.unwrap().len(), 2);
        assert!(st.delete_payment(pref).await.unwrap());
        assert_eq!(st.revenue_summary().await.unwrap().total_bdt, 700);
        assert!(p1 > 0);
    }

    #[tokio::test]
    async fn admin_sessions_persist_and_invalidate_on_rotation() {
        let st = mem_store();
        let exp = now() + 3600;
        st.session_create("sess_a", "admin_v1", exp).await.unwrap();
        assert!(st.session_valid("sess_a", "admin_v1").await.unwrap());
        // Rotating admin token immediately invalidates sessions tied to old admin_hash
        assert!(!st.session_valid("sess_a", "admin_v2").await.unwrap());
        st.session_delete("sess_a").await.unwrap();
        assert!(!st.session_valid("sess_a", "admin_v1").await.unwrap());
    }
}
