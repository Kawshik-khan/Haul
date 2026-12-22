//! PostgreSQL storage backend for `haul-license` (Neon, Supabase, or any Postgres via `DATABASE_URL`).
//! Designed for stateless/ephemeral hosts like Render Free where local SQLite files don't survive restarts.

use crate::store::{
    ends, key_id_of, lid_of, now, Activation, ActivationRow, AppVersionCount, AuditRow, ExpiringCounts, FunnelStats,
    LicenseFilter, LicenseRow, MethodRevenue, MonthPoint, NewPayment, NewRequest, PaymentRow, RequestRow, RevenueSummary,
    Totals, TRIAL_SECS, YEAR_SECS,
};
use anyhow::{Context, Result};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions, PgRow},
    PgPool, Postgres, QueryBuilder, Row,
};
use std::{str::FromStr, time::Duration};

pub struct PgStore(PgPool);

const LICENSE_SELECT: &str = "SELECT k.id, k.order_ref, k.plan, k.max_devices,
    (SELECT COUNT(*) FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)::BIGINT AS active_devices,
    k.status, k.created_at, k.used_at,
    (SELECT MAX(GREATEST(a.activated_at, COALESCE(a.last_refresh, 0))) FROM activations a WHERE a.key_id=k.id)::BIGINT AS last_seen,
    k.key_hash, k.expires_at,
    (SELECT a.app_ver FROM activations a WHERE a.key_id=k.id AND a.app_ver IS NOT NULL AND a.app_ver!=''
     ORDER BY (a.deactivated_at IS NOT NULL) ASC, GREATEST(a.activated_at, COALESCE(a.last_refresh, 0)) DESC, a.id DESC LIMIT 1) AS app_ver
  FROM license_keys k";

fn license_row(r: &PgRow) -> LicenseRow {
    let id: i64 = r.get(0);
    let active_devices: i64 = r.get(4);
    let raw: String = r.get(5);
    let expires_at: Option<i64> = r.get(10);
    let status = match raw.as_str() {
        "revoked" => "revoked",
        "unused" => "unused",
        _ if expires_at.is_some_and(|e| e <= now()) => "expired",
        _ if active_devices > 0 => "active",
        _ => "free",
    };
    let hash: Vec<u8> = r.get(9);
    LicenseRow {
        id,
        lid: lid_of(id),
        order_ref: r.get(1),
        plan: r.get(2),
        max_devices: r.get(3),
        active_devices,
        status: status.into(),
        expires_at,
        created_at: r.get(6),
        used_at: r.get(7),
        last_seen: r.get(8),
        hash_prefix: hex::encode(&hash[..hash.len().min(6)]),
        app_ver: r.get(11),
    }
}

fn audit_row(r: &PgRow) -> AuditRow {
    AuditRow {
        at: r.get(0),
        event: r.get(1),
        key_id: r.get(2),
        device_hash: r.get(3),
        ip_hash: r.get(4),
    }
}

fn request_row(r: &PgRow) -> RequestRow {
    RequestRow {
        id: r.get(0),
        at: r.get(1),
        email: r.get(2),
        payment: r.get(3),
        trx_id: r.get(4),
        sender: r.get(5),
        note: r.get(6),
        device_hash: r.get(7),
        status: r.get(8),
        key_id: r.get(9),
        handled_at: r.get(10),
    }
}

fn payment_row(r: &PgRow) -> PaymentRow {
    let key_id: Option<i64> = r.get(2);
    PaymentRow {
        id: r.get(0),
        at: r.get(1),
        key_id,
        lid: key_id.map(lid_of),
        order_ref: r.get(3),
        kind: r.get(4),
        amount: r.get(5),
        method: r.get(6),
        plan: r.get(7),
        note: r.get(8),
    }
}

fn push_license_where<'a>(qb: &mut QueryBuilder<'a, Postgres>, f: &'a LicenseFilter<'a>) {
    let now_ts = now();
    let days = f.expiring_days.clamp(1, 365);
    let soon_ts = now_ts + days * 86400;
    qb.push(" WHERE 1=1");
    match f.status {
        "expired" => {
            qb.push(" AND k.status='used' AND k.expires_at IS NOT NULL AND k.expires_at <= ");
            qb.push_bind(now_ts);
        }
        "expiring" => {
            qb.push(" AND k.status!='revoked' AND k.expires_at IS NOT NULL AND k.expires_at > ");
            qb.push_bind(now_ts);
            qb.push(" AND k.expires_at <= ");
            qb.push_bind(soon_ts);
        }
        "active" => {
            qb.push(" AND k.status='used' AND (k.expires_at IS NULL OR k.expires_at > ");
            qb.push_bind(now_ts);
            qb.push(") AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)");
        }
        "free" => {
            qb.push(" AND k.status='used' AND (k.expires_at IS NULL OR k.expires_at > ");
            qb.push_bind(now_ts);
            qb.push(") AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)");
        }
        "unused" => {
            qb.push(" AND k.status='unused'");
        }
        "revoked" => {
            qb.push(" AND k.status='revoked'");
        }
        _ => {}
    }
    let q = f.q.trim();
    if !q.is_empty() {
        let id_q = q.strip_prefix("lic_").unwrap_or(q).parse::<i64>().ok();
        let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        qb.push(" AND (k.order_ref ILIKE ");
        qb.push_bind(like);
        qb.push(" ESCAPE '\\' OR k.id = ");
        qb.push_bind(id_q.unwrap_or(-1));
        qb.push(")");
    }
    if let Some(ver) = f.app_ver.map(str::trim).filter(|s| !s.is_empty()) {
        if ver == "unknown" {
            qb.push(" AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL AND (a.app_ver IS NULL OR a.app_ver=''))");
        } else {
            qb.push(" AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL AND a.app_ver = ");
            qb.push_bind(ver.to_string());
            qb.push(")");
        }
    }
}

impl PgStore {
    pub async fn open(url: &str) -> Result<Self> {
        // statement_cache_capacity(0) keeps queries compatible with both Neon and Supabase PgBouncer poolers.
        let opts = PgConnectOptions::from_str(url)
            .context("invalid DATABASE_URL")?
            .statement_cache_capacity(0);
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(30))
            .connect_with(opts)
            .await
            .context("failed to connect to PostgreSQL (DATABASE_URL)")?;

        let ddl = [
            "CREATE TABLE IF NOT EXISTS license_keys(
               id BIGSERIAL PRIMARY KEY,
               key_hash BYTEA NOT NULL UNIQUE,
               status TEXT NOT NULL DEFAULT 'unused',
               plan TEXT NOT NULL DEFAULT 'lifetime',
               max_devices BIGINT NOT NULL DEFAULT 1,
               order_ref TEXT,
               created_at BIGINT NOT NULL,
               used_at BIGINT,
               revoked_at BIGINT,
               expires_at BIGINT)",
            "CREATE TABLE IF NOT EXISTS activations(
               id BIGSERIAL PRIMARY KEY,
               key_id BIGINT NOT NULL REFERENCES license_keys(id),
               device_hash TEXT NOT NULL,
               activated_at BIGINT NOT NULL,
               last_refresh BIGINT,
               deactivated_at BIGINT,
               app_ver TEXT,
               UNIQUE(key_id, device_hash))",
            "CREATE TABLE IF NOT EXISTS trials(
               device_hash TEXT PRIMARY KEY,
               started_at BIGINT NOT NULL,
               expires_at BIGINT NOT NULL,
               app_ver TEXT)",
            "CREATE TABLE IF NOT EXISTS audit_log(
               id BIGSERIAL PRIMARY KEY,
               at BIGINT NOT NULL,
               event TEXT NOT NULL,
               key_id BIGINT,
               device_hash TEXT,
               ip_hash TEXT)",
            "CREATE INDEX IF NOT EXISTS audit_dev ON audit_log(device_hash, event, at)",
            "CREATE INDEX IF NOT EXISTS audit_at ON audit_log(event, at)",
            "CREATE TABLE IF NOT EXISTS key_requests(
               id BIGSERIAL PRIMARY KEY,
               at BIGINT NOT NULL,
               email TEXT NOT NULL,
               payment TEXT NOT NULL,
               trx_id TEXT NOT NULL,
               sender TEXT,
               note TEXT,
               device_hash TEXT,
               status TEXT NOT NULL DEFAULT 'new',
               key_id BIGINT,
               handled_at BIGINT)",
            "CREATE INDEX IF NOT EXISTS req_status ON key_requests(status, id)",
            "CREATE TABLE IF NOT EXISTS payments(
               id BIGSERIAL PRIMARY KEY,
               at BIGINT NOT NULL,
               key_id BIGINT REFERENCES license_keys(id),
               kind TEXT NOT NULL,
               amount BIGINT NOT NULL,
               method TEXT NOT NULL,
               plan TEXT NOT NULL,
               note TEXT)",
            "CREATE INDEX IF NOT EXISTS pay_at ON payments(at)",
            "CREATE INDEX IF NOT EXISTS pay_key ON payments(key_id)",
            "CREATE TABLE IF NOT EXISTS admin_sessions(
               token_hash TEXT PRIMARY KEY,
               admin_hash TEXT NOT NULL,
               expires_at BIGINT NOT NULL)",
            "ALTER TABLE license_keys ADD COLUMN IF NOT EXISTS expires_at BIGINT",
            "ALTER TABLE activations ADD COLUMN IF NOT EXISTS app_ver TEXT",
            "ALTER TABLE trials ADD COLUMN IF NOT EXISTS app_ver TEXT",
            "INSERT INTO payments(at, key_id, kind, amount, method, plan, note)
             SELECT COALESCE(r.handled_at, r.at), r.key_id, 'sale', 100, r.payment, '1year', r.trx_id
             FROM key_requests r
             WHERE r.status='done' AND r.key_id IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.key_id=r.key_id AND p.kind='sale')",
        ];
        for stmt in ddl {
            sqlx::query(stmt).execute(&pool).await.with_context(|| format!("postgres schema init failed on: {stmt}"))?;
        }
        Ok(PgStore(pool))
    }

    pub async fn insert_key(&self, hash: &[u8], plan: &str, max_devices: i64, order_ref: Option<&str>) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO license_keys(key_hash, plan, max_devices, order_ref, created_at)
             VALUES($1,$2,$3,$4,$5) RETURNING id",
        )
        .bind(hash)
        .bind(plan)
        .bind(max_devices)
        .bind(order_ref)
        .bind(now())
        .fetch_one(&self.0)
        .await?;
        Ok(id)
    }

    pub async fn trial(&self, device: &str, claimed_start: Option<i64>, app_ver: Option<&str>) -> Result<(i64, i64)> {
        if let Some(t) = sqlx::query_as::<_, (i64, i64)>("SELECT started_at, expires_at FROM trials WHERE device_hash=$1")
            .bind(device)
            .fetch_optional(&self.0)
            .await?
        {
            if let Some(ver) = app_ver {
                let _ = sqlx::query("UPDATE trials SET app_ver=$2 WHERE device_hash=$1").bind(device).bind(ver).execute(&self.0).await;
            }
            return Ok(t);
        }
        let n = now();
        let started = claimed_start.filter(|&s| s > 0).map_or(n, |s| s.min(n));
        let expires = started + TRIAL_SECS;
        let res = sqlx::query(
            "INSERT INTO trials(device_hash, started_at, expires_at, app_ver)
             VALUES($1,$2,$3,$4) ON CONFLICT(device_hash) DO NOTHING",
        )
        .bind(device)
        .bind(started)
        .bind(expires)
        .bind(app_ver)
        .execute(&self.0)
        .await?;
        if res.rows_affected() == 0 {
            let t: (i64, i64) = sqlx::query_as("SELECT started_at, expires_at FROM trials WHERE device_hash=$1")
                .bind(device)
                .fetch_one(&self.0)
                .await?;
            return Ok(t);
        }
        Ok((started, expires))
    }

    pub async fn activate(&self, hash: &[u8], device: &str, app_ver: Option<&str>) -> Result<(Activation, Option<i64>)> {
        let mut tx = self.0.begin().await?;
        let row: Option<(i64, String, String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT id, status, plan, max_devices, expires_at FROM license_keys WHERE key_hash=$1 FOR UPDATE",
        )
        .bind(hash)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, status, plan, max_devices, expires_at)) = row else {
            return Ok((Activation::Invalid, None));
        };
        if status == "revoked" {
            return Ok((Activation::Invalid, Some(id)));
        }
        let n = now();
        let expires = ends(&plan, expires_at, n);
        if expires.is_some_and(|e| e <= n) {
            return Ok((Activation::Expired, Some(id)));
        }
        let mine: Option<(Option<i64>,)> =
            sqlx::query_as("SELECT deactivated_at FROM activations WHERE key_id=$1 AND device_hash=$2")
                .bind(id)
                .bind(device)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((None,)) = mine {
            if let Some(ver) = app_ver {
                sqlx::query("UPDATE activations SET app_ver=$3 WHERE key_id=$1 AND device_hash=$2")
                    .bind(id)
                    .bind(device)
                    .bind(ver)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }
            return Ok((Activation::Ok { lid: lid_of(id), plan, expires }, Some(id)));
        }
        let (active,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM activations WHERE key_id=$1 AND deactivated_at IS NULL")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if active >= max_devices {
            return Ok((Activation::AlreadyUsed, Some(id)));
        }
        sqlx::query(
            "INSERT INTO activations(key_id, device_hash, activated_at, app_ver) VALUES($1,$2,$3,$4)
             ON CONFLICT(key_id, device_hash)
             DO UPDATE SET activated_at=$3, deactivated_at=NULL, app_ver=COALESCE($4, activations.app_ver)",
        )
        .bind(id)
        .bind(device)
        .bind(n)
        .bind(app_ver)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE license_keys SET status='used', used_at=COALESCE(used_at, $2), expires_at=$3 WHERE id=$1")
            .bind(id)
            .bind(n)
            .bind(expires)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok((Activation::Ok { lid: lid_of(id), plan, expires }, Some(id)))
    }

    pub async fn refresh(&self, lid: &str, device: &str, app_ver: Option<&str>) -> Result<Option<(String, Option<i64>)>> {
        let Some(id) = key_id_of(lid) else { return Ok(None) };
        let row: Option<(String, Option<i64>, i64)> = sqlx::query_as(
            "SELECT k.plan, k.expires_at, COALESCE(k.used_at, a.activated_at)
             FROM license_keys k JOIN activations a ON a.key_id=k.id
             WHERE k.id=$1 AND a.device_hash=$2 AND k.status!='revoked' AND a.deactivated_at IS NULL",
        )
        .bind(id)
        .bind(device)
        .fetch_optional(&self.0)
        .await?;
        let plan = row.map(|(p, exp, used)| {
            let e = ends(&p, exp, used);
            (p, e)
        });
        if plan.is_some() {
            sqlx::query(
                "UPDATE activations SET last_refresh=$3, app_ver=COALESCE($4, app_ver)
                 WHERE key_id=$1 AND device_hash=$2",
            )
            .bind(id)
            .bind(device)
            .bind(now())
            .bind(app_ver)
            .execute(&self.0)
            .await?;
        }
        Ok(plan)
    }

    pub async fn deactivate(&self, lid: &str, device: &str) -> Result<bool> {
        let Some(id) = key_id_of(lid) else { return Ok(false) };
        let res = sqlx::query(
            "UPDATE activations SET deactivated_at=$3 WHERE key_id=$1 AND device_hash=$2 AND deactivated_at IS NULL",
        )
        .bind(id)
        .bind(device)
        .bind(now())
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn revoke(&self, hash: &[u8]) -> Result<bool> {
        let res = sqlx::query("UPDATE license_keys SET status='revoked', revoked_at=$2 WHERE key_hash=$1")
            .bind(hash)
            .bind(now())
            .execute(&self.0)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn reset(&self, hash: &[u8]) -> Result<usize> {
        let res = sqlx::query(
            "UPDATE activations SET deactivated_at=$2
             WHERE deactivated_at IS NULL AND key_id=(SELECT id FROM license_keys WHERE key_hash=$1)",
        )
        .bind(hash)
        .bind(now())
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected() as usize)
    }

    pub async fn audit(&self, event: &str, key_id: Option<i64>, device: Option<&str>, ip_hash: &str) {
        let _ = sqlx::query(
            "INSERT INTO audit_log(at, event, key_id, device_hash, ip_hash) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(now())
        .bind(event)
        .bind(key_id)
        .bind(device)
        .bind(ip_hash)
        .execute(&self.0)
        .await;
    }

    pub async fn device_fails(&self, device: &str, since: i64) -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM audit_log WHERE device_hash=$1 AND event='activate_fail' AND at>=$2",
        )
        .bind(device)
        .bind(since)
        .fetch_one(&self.0)
        .await
        .unwrap_or(0)
    }

    pub async fn all_fails(&self, since: i64) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log WHERE event='activate_fail' AND at>=$1")
            .bind(since)
            .fetch_one(&self.0)
            .await
            .unwrap_or(0)
    }

    pub async fn totals(&self, expiring_days: i64) -> Result<Totals> {
        let now_ts = now();
        let days = expiring_days.clamp(1, 365);
        let soon_ts = now_ts + days * 86400;
        let trials_running: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM trials t WHERE t.expires_at > $1
             AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        let keys: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM license_keys").fetch_one(&self.0).await?;
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM license_keys k WHERE k.status='used' AND (k.expires_at IS NULL OR k.expires_at > $1)
             AND EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        let unused: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM license_keys WHERE status='unused'")
            .fetch_one(&self.0)
            .await?;
        let free: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM license_keys k WHERE k.status='used' AND (k.expires_at IS NULL OR k.expires_at > $1)
             AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.key_id=k.id AND a.deactivated_at IS NULL)",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        let expiring: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM license_keys k WHERE k.status!='revoked' AND k.expires_at IS NOT NULL
             AND k.expires_at > $1 AND k.expires_at <= $2",
        )
        .bind(now_ts)
        .bind(soon_ts)
        .fetch_one(&self.0)
        .await?;
        let revoked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM license_keys WHERE status='revoked'")
            .fetch_one(&self.0)
            .await?;
        let expired: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM license_keys WHERE status='used' AND expires_at IS NOT NULL AND expires_at <= $1",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        Ok(Totals { keys, active, unused, free, expiring, expiring_days: days, revoked, expired, trials_running })
    }

    pub async fn app_versions(&self) -> Result<Vec<AppVersionCount>> {
        let now_ts = now();
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT ver, SUM(active_pc)::BIGINT AS active_pcs, SUM(trial_pc)::BIGINT AS trials
             FROM (
               SELECT COALESCE(NULLIF(a.app_ver, ''), 'unknown') AS ver, 1::BIGINT AS active_pc, 0::BIGINT AS trial_pc
               FROM activations a
               JOIN license_keys k ON k.id = a.key_id
               WHERE a.deactivated_at IS NULL
                 AND k.status != 'revoked'
                 AND (k.expires_at IS NULL OR k.expires_at > $1)
               UNION ALL
               SELECT COALESCE(NULLIF(t.app_ver, ''), 'unknown') AS ver, 0::BIGINT AS active_pc, 1::BIGINT AS trial_pc
               FROM trials t
               WHERE t.expires_at > $1
                 AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)
             ) sub
             GROUP BY ver
             ORDER BY (SUM(active_pc) + SUM(trial_pc)) DESC, ver DESC",
        )
        .bind(now_ts)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(version, active_pcs, trials)| AppVersionCount { version, active_pcs, trials, total: active_pcs + trials })
            .collect())
    }

    pub async fn licenses(&self, f: &LicenseFilter<'_>, limit: i64, offset: i64) -> Result<(Vec<LicenseRow>, i64)> {
        let mut cqb: QueryBuilder<Postgres> = QueryBuilder::new("SELECT COUNT(*) FROM license_keys k");
        push_license_where(&mut cqb, f);
        let total: i64 = cqb.build_query_scalar().fetch_one(&self.0).await?;

        let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(LICENSE_SELECT);
        push_license_where(&mut qb, f);
        if f.status == "expiring" {
            qb.push(" ORDER BY k.expires_at ASC, k.id DESC");
        } else {
            qb.push(" ORDER BY k.id DESC");
        }
        qb.push(" LIMIT ");
        qb.push_bind(limit.clamp(1, 500));
        qb.push(" OFFSET ");
        qb.push_bind(offset.max(0));
        let rows: Vec<LicenseRow> = qb.build().fetch_all(&self.0).await?.iter().map(license_row).collect();
        Ok((rows, total))
    }

    pub async fn licenses_export(&self, f: &LicenseFilter<'_>) -> Result<Vec<LicenseRow>> {
        let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(LICENSE_SELECT);
        push_license_where(&mut qb, f);
        if f.status == "expiring" {
            qb.push(" ORDER BY k.expires_at ASC, k.id DESC");
        } else {
            qb.push(" ORDER BY k.id DESC");
        }
        let rows: Vec<LicenseRow> = qb.build().fetch_all(&self.0).await?.iter().map(license_row).collect();
        Ok(rows)
    }

    pub async fn license(&self, id: i64) -> Result<Option<LicenseRow>> {
        let sql = format!("{LICENSE_SELECT} WHERE k.id=$1");
        let row = sqlx::query(&sql).bind(id).fetch_optional(&self.0).await?;
        Ok(row.as_ref().map(license_row))
    }

    pub async fn license_by_hash(&self, hash: &[u8]) -> Result<Option<LicenseRow>> {
        let sql = format!("{LICENSE_SELECT} WHERE k.key_hash=$1");
        let row = sqlx::query(&sql).bind(hash).fetch_optional(&self.0).await?;
        Ok(row.as_ref().map(license_row))
    }

    pub async fn activations_of(&self, id: i64) -> Result<Vec<ActivationRow>> {
        let rows = sqlx::query(
            "SELECT device_hash, activated_at, last_refresh, deactivated_at, app_ver
             FROM activations WHERE key_id=$1
             ORDER BY (deactivated_at IS NOT NULL) ASC, activated_at DESC",
        )
        .bind(id)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ActivationRow {
                device_hash: r.get(0),
                activated_at: r.get(1),
                last_refresh: r.get(2),
                deactivated_at: r.get(3),
                app_ver: r.get(4),
            })
            .collect())
    }

    pub async fn history_of(&self, id: i64, limit: i64) -> Result<Vec<AuditRow>> {
        let rows = sqlx::query(
            "SELECT at, event, key_id, device_hash, ip_hash FROM audit_log WHERE key_id=$1 ORDER BY id DESC LIMIT $2",
        )
        .bind(id)
        .bind(limit)
        .fetch_all(&self.0)
        .await?;
        Ok(rows.iter().map(audit_row).collect())
    }

    pub async fn audit_log(&self, events: &[&str], limit: i64) -> Result<Vec<AuditRow>> {
        self.audit_log_inner(events, Some(limit.clamp(1, 1000))).await
    }

    pub async fn audit_log_export(&self, events: &[&str]) -> Result<Vec<AuditRow>> {
        self.audit_log_inner(events, None).await
    }

    async fn audit_log_inner(&self, events: &[&str], limit: Option<i64>) -> Result<Vec<AuditRow>> {
        let mut qb: QueryBuilder<Postgres> = QueryBuilder::new("SELECT at, event, key_id, device_hash, ip_hash FROM audit_log");
        if !events.is_empty() {
            let list: Vec<String> = events.iter().map(|s| (*s).to_string()).collect();
            qb.push(" WHERE event = ANY(");
            qb.push_bind(list);
            qb.push(")");
        }
        qb.push(" ORDER BY id DESC");
        if let Some(n) = limit {
            qb.push(" LIMIT ");
            qb.push_bind(n);
        }
        let rows = qb.build().fetch_all(&self.0).await?;
        Ok(rows.iter().map(audit_row).collect())
    }

    pub async fn count_event(&self, event: &str, since: i64) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log WHERE event=$1 AND at>=$2")
            .bind(event)
            .bind(since)
            .fetch_one(&self.0)
            .await
            .unwrap_or(0)
    }

    pub async fn fails_by_hour(&self) -> Result<Vec<i64>> {
        let n = now();
        let start = (n / 3600 - 23) * 3600;
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT ((at - $1) / 3600)::BIGINT AS bucket, COUNT(*)
             FROM audit_log WHERE event='activate_fail' AND at>=$1
             GROUP BY bucket",
        )
        .bind(start)
        .fetch_all(&self.0)
        .await?;
        let mut out = vec![0i64; 24];
        for (h, k) in rows {
            if (0..24).contains(&h) {
                out[h as usize] = k;
            }
        }
        Ok(out)
    }

    pub async fn blocked_devices(&self, limit: i64) -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM (
               SELECT device_hash FROM audit_log
               WHERE event='activate_fail' AND at>=$1 AND device_hash IS NOT NULL
               GROUP BY device_hash HAVING COUNT(*) >= $2
             ) sub",
        )
        .bind(now() - 86400)
        .bind(limit)
        .fetch_one(&self.0)
        .await
        .unwrap_or(0)
    }

    pub async fn revoke_id(&self, id: i64) -> Result<bool> {
        let res = sqlx::query("UPDATE license_keys SET status='revoked', revoked_at=$2 WHERE id=$1 AND status!='revoked'")
            .bind(id)
            .bind(now())
            .execute(&self.0)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn reset_id(&self, id: i64) -> Result<usize> {
        let res = sqlx::query("UPDATE activations SET deactivated_at=$2 WHERE key_id=$1 AND deactivated_at IS NULL")
            .bind(id)
            .bind(now())
            .execute(&self.0)
            .await?;
        Ok(res.rows_affected() as usize)
    }

    pub async fn renew_id(&self, id: i64) -> Result<Option<i64>> {
        let n = now();
        let row: Option<(String, String, Option<i64>, Option<i64>)> =
            sqlx::query_as("SELECT plan, status, expires_at, used_at FROM license_keys WHERE id=$1")
                .bind(id)
                .fetch_optional(&self.0)
                .await?;
        let Some((plan, status, expires_at, used_at)) = row else { return Ok(None) };
        if plan != "1year" || status == "revoked" {
            return Ok(None);
        }
        let Some(used) = used_at else { return Ok(None) };
        let end = ends(&plan, expires_at, used).unwrap_or(n).max(n) + YEAR_SECS;
        sqlx::query("UPDATE license_keys SET expires_at=$2 WHERE id=$1")
            .bind(id)
            .bind(end)
            .execute(&self.0)
            .await?;
        Ok(Some(end))
    }

    pub async fn set_expires(&self, id: i64, expires_at: Option<i64>) -> Result<()> {
        sqlx::query("UPDATE license_keys SET expires_at=$2 WHERE id=$1")
            .bind(id)
            .bind(expires_at)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn add_request(&self, r: &NewRequest) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO key_requests(at, email, payment, trx_id, sender, note, device_hash)
             VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING id",
        )
        .bind(now())
        .bind(&r.email)
        .bind(&r.payment)
        .bind(&r.trx_id)
        .bind(&r.sender)
        .bind(&r.note)
        .bind(&r.device_hash)
        .fetch_one(&self.0)
        .await?;
        Ok(id)
    }

    pub async fn requests_from(&self, device: &str, since: i64) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM key_requests WHERE device_hash=$1 AND at>=$2")
            .bind(device)
            .bind(since)
            .fetch_one(&self.0)
            .await
            .unwrap_or(0)
    }

    pub async fn trx_seen(&self, trx_id: &str) -> bool {
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM key_requests WHERE LOWER(trx_id)=LOWER($1) AND status!='rejected' LIMIT 1",
        )
        .bind(trx_id)
        .fetch_optional(&self.0)
        .await
        .ok()
        .flatten()
        .is_some()
    }

    pub async fn requests(&self, status: &str, limit: i64) -> Result<Vec<RequestRow>> {
        let lim = limit.clamp(1, 500);
        let rows = if matches!(status, "new" | "done" | "rejected") {
            sqlx::query(
                "SELECT id, at, email, payment, trx_id, sender, note, device_hash, status, key_id, handled_at
                 FROM key_requests WHERE status=$1 ORDER BY id DESC LIMIT $2",
            )
            .bind(status)
            .bind(lim)
            .fetch_all(&self.0)
            .await?
        } else {
            sqlx::query(
                "SELECT id, at, email, payment, trx_id, sender, note, device_hash, status, key_id, handled_at
                 FROM key_requests ORDER BY id DESC LIMIT $1",
            )
            .bind(lim)
            .fetch_all(&self.0)
            .await?
        };
        Ok(rows.iter().map(request_row).collect())
    }

    pub async fn request(&self, id: i64) -> Result<Option<RequestRow>> {
        let row = sqlx::query(
            "SELECT id, at, email, payment, trx_id, sender, note, device_hash, status, key_id, handled_at
             FROM key_requests WHERE id=$1",
        )
        .bind(id)
        .fetch_optional(&self.0)
        .await?;
        Ok(row.as_ref().map(request_row))
    }

    pub async fn count_requests(&self, status: &str) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM key_requests WHERE status=$1")
            .bind(status)
            .fetch_one(&self.0)
            .await
            .unwrap_or(0)
    }

    pub async fn close_request(&self, id: i64, status: &str, key_id: Option<i64>) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE key_requests SET status=$2, key_id=$3, handled_at=$4 WHERE id=$1 AND status='new'",
        )
        .bind(id)
        .bind(status)
        .bind(key_id)
        .bind(now())
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn set_request_key(&self, id: i64, key_id: i64) -> Result<()> {
        sqlx::query("UPDATE key_requests SET key_id=$2 WHERE id=$1")
            .bind(id)
            .bind(key_id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn reopen_after_failure(&self, id: i64) -> Result<()> {
        sqlx::query("UPDATE key_requests SET status='new', handled_at=NULL WHERE id=$1 AND key_id IS NULL")
            .bind(id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn reopen_request(&self, id: i64) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE key_requests SET status='new', handled_at=NULL WHERE id=$1 AND status='rejected'",
        )
        .bind(id)
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn free_device(&self, id: i64, device: &str) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE activations SET deactivated_at=$3 WHERE key_id=$1 AND device_hash=$2 AND deactivated_at IS NULL",
        )
        .bind(id)
        .bind(device)
        .bind(now())
        .execute(&self.0)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn add_payment(&self, p: &NewPayment<'_>) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO payments(at, key_id, kind, amount, method, plan, note)
             VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING id",
        )
        .bind(now())
        .bind(p.key_id)
        .bind(p.kind)
        .bind(p.amount)
        .bind(p.method)
        .bind(p.plan)
        .bind(p.note)
        .fetch_one(&self.0)
        .await?;
        Ok(id)
    }

    pub async fn delete_payment(&self, id: i64) -> Result<bool> {
        let res = sqlx::query("DELETE FROM payments WHERE id=$1").bind(id).execute(&self.0).await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn payments(&self, limit: Option<i64>) -> Result<Vec<PaymentRow>> {
        let rows = if let Some(n) = limit {
            sqlx::query(
                "SELECT p.id, p.at, p.key_id, k.order_ref, p.kind, p.amount, p.method, p.plan, p.note
                 FROM payments p LEFT JOIN license_keys k ON k.id=p.key_id
                 ORDER BY p.id DESC LIMIT $1",
            )
            .bind(n.clamp(1, 500))
            .fetch_all(&self.0)
            .await?
        } else {
            sqlx::query(
                "SELECT p.id, p.at, p.key_id, k.order_ref, p.kind, p.amount, p.method, p.plan, p.note
                 FROM payments p LEFT JOIN license_keys k ON k.id=p.key_id
                 ORDER BY p.id DESC",
            )
            .fetch_all(&self.0)
            .await?
        };
        Ok(rows.iter().map(payment_row).collect())
    }

    pub async fn payments_of(&self, key_id: i64) -> Result<Vec<PaymentRow>> {
        let rows = sqlx::query(
            "SELECT p.id, p.at, p.key_id, k.order_ref, p.kind, p.amount, p.method, p.plan, p.note
             FROM payments p LEFT JOIN license_keys k ON k.id=p.key_id
             WHERE p.key_id=$1 ORDER BY p.id DESC",
        )
        .bind(key_id)
        .fetch_all(&self.0)
        .await?;
        Ok(rows.iter().map(payment_row).collect())
    }

    pub async fn revenue_summary(&self) -> Result<RevenueSummary> {
        let now_ts = now();
        let month_start: i64 = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM (date_trunc('month', to_timestamp($1) AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'))::BIGINT",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        let last_30d = now_ts - 30 * 86400;
        let row = sqlx::query(
            "SELECT
               COALESCE(SUM(amount), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN at >= $1 THEN amount ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN at >= $2 THEN amount ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN kind='sale' THEN amount ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN kind='renewal' THEN amount ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN kind='refund' THEN amount ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN kind='sale' THEN 1 ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN kind='renewal' THEN 1 ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN kind='refund' THEN 1 ELSE 0 END), 0)::BIGINT
             FROM payments",
        )
        .bind(month_start)
        .bind(last_30d)
        .fetch_one(&self.0)
        .await?;
        let unlogged_paid_keys: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM license_keys k
             WHERE k.status!='revoked' AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.key_id=k.id)",
        )
        .fetch_one(&self.0)
        .await?;
        Ok(RevenueSummary {
            total_bdt: row.get(0),
            this_month_bdt: row.get(1),
            last_30d_bdt: row.get(2),
            sales_bdt: row.get(3),
            renewals_bdt: row.get(4),
            refunds_bdt: row.get(5),
            sales_count: row.get(6),
            renewals_count: row.get(7),
            refunds_count: row.get(8),
            unlogged_paid_keys,
        })
    }

    pub async fn revenue_by_month(&self, months: i64) -> Result<Vec<MonthPoint>> {
        let now_ts = now();
        let n = months.clamp(1, 24);
        let rows: Vec<(String, i64, i64, i64, i64)> = sqlx::query_as(
            "WITH months AS (
               SELECT to_char(
                 date_trunc('month', to_timestamp($1) AT TIME ZONE 'UTC') - (gs * interval '1 month'),
                 'YYYY-MM'
               ) AS ym
               FROM generate_series(0, $2 - 1) AS gs
             )
             SELECT m.ym,
               COALESCE(SUM(p.amount), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN p.kind='sale' THEN p.amount ELSE 0 END), 0)::BIGINT,
               COALESCE(SUM(CASE WHEN p.kind='renewal' THEN p.amount ELSE 0 END), 0)::BIGINT,
               COUNT(p.id)::BIGINT
             FROM months m
             LEFT JOIN payments p
               ON to_char(to_timestamp(p.at) AT TIME ZONE 'UTC', 'YYYY-MM') = m.ym
             GROUP BY m.ym
             ORDER BY m.ym ASC",
        )
        .bind(now_ts)
        .bind(n)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(month, amount_bdt, sales_bdt, renewals_bdt, count)| MonthPoint { month, amount_bdt, sales_bdt, renewals_bdt, count })
            .collect())
    }

    pub async fn revenue_by_method(&self) -> Result<Vec<MethodRevenue>> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT method, COALESCE(SUM(amount), 0)::BIGINT AS total, COUNT(*)::BIGINT AS cnt
             FROM payments
             GROUP BY method
             ORDER BY total DESC, cnt DESC",
        )
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(method, amount_bdt, count)| MethodRevenue { method, amount_bdt, count })
            .collect())
    }

    pub async fn funnel(&self) -> Result<FunnelStats> {
        let now_ts = now();
        let trials_total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM trials").fetch_one(&self.0).await?;
        let trials_running: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM trials t WHERE t.expires_at > $1
             AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash AND a.deactivated_at IS NULL)",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        let trials_converted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM trials t WHERE EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash)",
        )
        .fetch_one(&self.0)
        .await?;
        let trials_expired_unconverted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM trials t WHERE t.expires_at <= $1
             AND NOT EXISTS (SELECT 1 FROM activations a WHERE a.device_hash=t.device_hash)",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        let direct_paid_devices: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT a.device_hash) FROM activations a
             WHERE NOT EXISTS (SELECT 1 FROM trials t WHERE t.device_hash=a.device_hash)",
        )
        .fetch_one(&self.0)
        .await?;
        let activations_7d: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE event='activate_ok' AND at>=$1")
                .bind(now_ts - 7 * 86400)
                .fetch_one(&self.0)
                .await?;
        let activations_30d: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE event='activate_ok' AND at>=$1")
                .bind(now_ts - 30 * 86400)
                .fetch_one(&self.0)
                .await?;
        Ok(FunnelStats {
            trials_total,
            trials_running,
            trials_converted,
            trials_expired_unconverted,
            direct_paid_devices,
            activations_7d,
            activations_30d,
        })
    }

    pub async fn expiring_counts(&self) -> Result<ExpiringCounts> {
        let now_ts = now();
        let in_days = |d: i64| {
            let pool = &self.0;
            async move {
                Ok::<i64, anyhow::Error>(
                    sqlx::query_scalar(
                        "SELECT COUNT(*) FROM license_keys k WHERE k.status!='revoked' AND k.expires_at IS NOT NULL
                         AND k.expires_at > $1 AND k.expires_at <= $2",
                    )
                    .bind(now_ts)
                    .bind(now_ts + d * 86400)
                    .fetch_one(pool)
                    .await?,
                )
            }
        };
        let expired: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM license_keys WHERE status='used' AND expires_at IS NOT NULL AND expires_at <= $1",
        )
        .bind(now_ts)
        .fetch_one(&self.0)
        .await?;
        Ok(ExpiringCounts {
            days_7: in_days(7).await?,
            days_14: in_days(14).await?,
            days_30: in_days(30).await?,
            days_60: in_days(60).await?,
            expired,
        })
    }

    // ---------- persistent admin sessions (survive Render Free restarts) ----------

    pub async fn session_create(&self, token_hash: &str, admin_hash: &str, expires_at: i64) -> Result<()> {
        let n = now();
        let _ = sqlx::query("DELETE FROM admin_sessions WHERE expires_at <= $1").bind(n).execute(&self.0).await;
        sqlx::query(
            "INSERT INTO admin_sessions(token_hash, admin_hash, expires_at) VALUES($1,$2,$3)
             ON CONFLICT(token_hash) DO UPDATE SET admin_hash=$2, expires_at=$3",
        )
        .bind(token_hash)
        .bind(admin_hash)
        .bind(expires_at)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    pub async fn session_valid(&self, token_hash: &str, admin_hash: &str) -> Result<bool> {
        let exp: Option<i64> = sqlx::query_scalar(
            "SELECT expires_at FROM admin_sessions WHERE token_hash=$1 AND admin_hash=$2",
        )
        .bind(token_hash)
        .bind(admin_hash)
        .fetch_optional(&self.0)
        .await?;
        Ok(exp.is_some_and(|e| e > now()))
    }

    pub async fn session_delete(&self, token_hash: &str) -> Result<()> {
        sqlx::query("DELETE FROM admin_sessions WHERE token_hash=$1").bind(token_hash).execute(&self.0).await?;
        Ok(())
    }
}
