//! 3-day trial, then locked until an activation key is entered.
//! Design: docs/activation-system-design.md.
//!
//! - The trial starts on first run. The license server remembers each device's start
//!   (a signed trial token), so reinstalling does not give a new trial. Offline, the
//!   first-run time is kept, HMAC-sealed, in three places (settings, registry, a file).
//! - A system clock moved back past the last time Haul saw locks it.
//! - Activation sends the key to the server, which binds it to this device and returns
//!   a license token signed with Ed25519. Only the public key is built in, so tokens are
//!   checked offline and cannot be forged. Every 30 days the token is refreshed (revocation);
//!   offline, it keeps working 30 more days.
//! - The lock is enforced in the engine (engine.rs), not only in the UI.

use crate::{db::{now, Db}, engine::Engine};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};
use tauri::Emitter;

pub const TRIAL_SECS: i64 = 72 * 3600;
/// How long past `refresh_after` a license keeps working without reaching the server.
const GRACE_SECS: i64 = 30 * 24 * 3600;
/// Clock may run this far behind the last time seen (time sync, DST) before it counts as moved back.
const ROLLBACK_SLACK: i64 = 600;
const TICK: Duration = Duration::from_secs(600);

/// Ed25519 public key of the license server (`haul-license pubkey`).
/// Release builds set HAUL_LICENSE_PUBKEY at build time to the production key.
const PUBKEY_HEX: &str = match option_env!("HAUL_LICENSE_PUBKEY") {
    Some(k) => k,
    None => "885eaffcbc43e01f0e1895da0e18d56d5fa11a1976a2981e4f78aa8ddd80f64b",
};
/// Release builds set HAUL_LICENSE_SERVER at build time.
const SERVER: &str = match option_env!("HAUL_LICENSE_SERVER") {
    Some(s) => s,
    None => "http://127.0.0.1:8787",
};

const K_TRIAL: &str = "lic_trial_token";
const K_LICENSE: &str = "lic_token";
const K_LOCAL: &str = "lic_local";
const K_REVOKED: &str = "lic_revoked";

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Status {
    /// trial | active | locked
    pub state: &'static str,
    /// why it is locked: trial_over | clock | revoked | refresh_needed | expired
    pub reason: Option<&'static str>,
    pub trial_ends_at: Option<i64>,
    pub plan: Option<String>,
    /// end of a 1-year license; None for lifetime
    pub expires_at: Option<i64>,
    pub now: i64,
}

impl Status {
    pub fn unlocked(&self) -> bool {
        self.state != "locked"
    }
}

pub struct License {
    pub dev: String,
    status: Mutex<Status>,
}

// ---------- key format (same as license-server/src/keys.rs) ----------

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const BODY: usize = 29;

fn val(c: u8) -> Option<u32> {
    ALPHABET.iter().position(|&a| a == c).map(|p| p as u32)
}

fn check_symbol(body: &[u8]) -> u8 {
    const N: u32 = 32;
    let mut factor = 2;
    let mut sum = 0;
    for &c in body.iter().rev() {
        let mut addend = factor * val(c).unwrap_or(0);
        factor = if factor == 2 { 1 } else { 2 };
        addend = addend / N + addend % N;
        sum += addend;
    }
    ALPHABET[((N - sum % N) % N) as usize]
}

/// The key in canonical form, or None for a typo, before anything is sent.
pub fn normalize(input: &str) -> Option<String> {
    let mut s: String = input.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect();
    if s.len() == BODY + 1 + 4 && s.starts_with("HAUL") {
        s.drain(..4);
    }
    let s: String = s
        .chars()
        .map(|c| match c {
            'O' => '0',
            'I' | 'L' => '1',
            x => x,
        })
        .collect();
    if s.len() != BODY + 1 || !s.bytes().all(|b| val(b).is_some()) {
        return None;
    }
    let (body, chk) = s.as_bytes().split_at(BODY);
    (check_symbol(body) == chk[0]).then_some(s)
}

// ---------- device and tokens ----------

#[cfg(windows)]
fn machine_id() -> Option<String> {
    use winreg::{enums::*, RegKey};
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SOFTWARE\Microsoft\Cryptography", KEY_READ | KEY_WOW64_64KEY)
        .ok()?
        .get_value::<String, _>("MachineGuid")
        .ok()
        .filter(|s| !s.is_empty())
}
#[cfg(not(windows))]
fn machine_id() -> Option<String> {
    std::fs::read_to_string("/etc/machine-id").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// SHA-256 of the machine id: the raw id never leaves the PC.
fn device_hash(data_dir: &Path) -> String {
    let id = machine_id().unwrap_or_else(|| {
        let p = data_dir.join(".device");
        std::fs::read_to_string(&p).unwrap_or_else(|_| {
            let id = crate::bridge::new_token();
            let _ = std::fs::write(&p, &id);
            id
        })
    });
    hex::encode(Sha256::digest(format!("haul-device-v1{id}")))
}

fn verify(token: &str) -> Option<Value> {
    let key: [u8; 32] = hex::decode(PUBKEY_HEX).ok()?.try_into().ok()?;
    let key = VerifyingKey::from_bytes(&key).ok()?;
    let (body, sig) = token.split_once('.')?;
    let sig: [u8; 64] = B64.decode(sig).ok()?.try_into().ok()?;
    key.verify(body.as_bytes(), &Signature::from_bytes(&sig)).ok()?;
    serde_json::from_slice(&B64.decode(body).ok()?).ok()
}

/// A token's payload, if it is genuine, of this kind, and for this device.
fn token_for(token: Option<String>, typ: &str, dev: &str) -> Option<Value> {
    let p = verify(&token?)?;
    (p["typ"] == typ && p["dev"] == dev).then_some(p)
}

// ---------- the offline first-run record ----------

fn seal(dev: &str, first: i64, last: i64) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(&Sha256::digest(format!("haul-trial-v1{dev}"))).expect("hmac");
    m.update(format!("{first}|{last}").as_bytes());
    format!("{first}|{last}|{}", hex::encode(m.finalize().into_bytes()))
}

fn unseal(dev: &str, s: &str) -> Option<(i64, i64)> {
    let mut it = s.trim().splitn(3, '|');
    let first: i64 = it.next()?.parse().ok()?;
    let last: i64 = it.next()?.parse().ok()?;
    (seal(dev, first, last) == s.trim()).then_some((first, last))
}

/// Kept outside the install folder (%LOCALAPPDATA%\Haul) and the installer's registry key,
/// so uninstalling and reinstalling does not wipe the record.
fn mirror_file() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("HaulState").join("t"))
}
#[cfg(windows)]
const REG_PATH: &str = r"Software\HaulState";

#[cfg(windows)]
fn read_reg() -> Option<String> {
    use winreg::{enums::*, RegKey};
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(REG_PATH).ok()?.get_value("t").ok()
}
#[cfg(windows)]
fn write_reg(v: &str) {
    use winreg::{enums::*, RegKey};
    if let Ok((k, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(REG_PATH) {
        let _ = k.set_value("t", &v.to_string());
    }
}
#[cfg(not(windows))]
fn read_reg() -> Option<String> {
    None
}
#[cfg(not(windows))]
fn write_reg(_: &str) {}

/// (first run, last seen) from the three copies: the earliest first run and the latest
/// time seen win, so restoring an old copy gains nothing. A copy that is there but
/// fails its seal was edited: that counts as a trial already over.
fn read_local(db: &Db, dev: &str, now: i64) -> (i64, i64) {
    let copies = [db.setting(K_LOCAL), read_reg(), mirror_file().and_then(|p| std::fs::read_to_string(p).ok())];
    let mut first = i64::MAX;
    let mut last = i64::MIN;
    let mut tampered = false;
    for c in copies.iter().flatten() {
        match unseal(dev, c) {
            Some((f, l)) => {
                first = first.min(f);
                last = last.max(l);
            }
            None => tampered = true,
        }
    }
    if tampered {
        first = first.min(now - TRIAL_SECS);
    }
    if first == i64::MAX {
        first = now; // first run on this PC
    }
    (first, last.max(first))
}

fn write_local(db: &Db, dev: &str, first: i64, last: i64) {
    let v = seal(dev, first, last);
    let _ = db.set_setting(K_LOCAL, &v);
    write_reg(&v);
    if let Some(p) = mirror_file() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, &v);
    }
}

// ---------- the decision ----------

struct Facts {
    now: i64,
    license: Option<Value>,
    revoked: bool,
    trial: Option<(i64, i64)>, // server's (started, expires)
    local_first: i64,
    last_seen: i64,
}

fn decide(f: &Facts) -> Status {
    let st = |state, reason, trial_ends_at, plan| Status { state, reason, trial_ends_at, plan, expires_at: None, now: f.now };
    if f.revoked {
        return st("locked", Some("revoked"), None, None);
    }
    if let Some(l) = &f.license {
        let plan = l["plan"].as_str().map(String::from);
        let refresh_after = l["refresh_after"].as_i64().unwrap_or(0);
        let expires = l["expires"].as_i64();
        let with_end = |s: Status| Status { expires_at: expires, ..s };
        if let Some(e) = expires {
            // a license that ends can't be stretched by turning the clock back
            if f.now + ROLLBACK_SLACK < f.last_seen {
                return with_end(st("locked", Some("clock"), None, plan));
            }
            if f.now >= e {
                return with_end(st("locked", Some("expired"), None, plan));
            }
        }
        return with_end(if f.now <= refresh_after + GRACE_SECS {
            st("active", None, None, plan)
        } else {
            st("locked", Some("refresh_needed"), None, plan)
        });
    }
    let started = f.trial.map_or(f.local_first, |(s, _)| s.min(f.local_first));
    let mut ends = started + TRIAL_SECS;
    if let Some((_, e)) = f.trial {
        ends = ends.min(e);
    }
    if f.now + ROLLBACK_SLACK < f.last_seen {
        return st("locked", Some("clock"), Some(ends), None);
    }
    if f.now < ends {
        st("trial", None, Some(ends), None)
    } else {
        st("locked", Some("trial_over"), Some(ends), None)
    }
}

impl License {
    pub fn new(db: &Db, data_dir: &Path) -> Self {
        let dev = device_hash(data_dir);
        let status = Self::compute(db, &dev);
        License { dev, status: Mutex::new(status) }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn unlocked(&self) -> bool {
        self.status.lock().unwrap().unlocked()
    }

    /// Reads everything, decides, and moves "last seen" forward (never back).
    fn compute(db: &Db, dev: &str) -> Status {
        let n = now();
        let (local_first, last_seen) = read_local(db, dev, n);
        let trial = token_for(db.setting(K_TRIAL), "trial", dev)
            .and_then(|p| Some((p["started"].as_i64()?, p["expires"].as_i64()?)));
        let facts = Facts {
            now: n,
            license: token_for(db.setting(K_LICENSE), "license", dev),
            revoked: db.setting(K_REVOKED).as_deref() == Some("1"),
            trial,
            local_first,
            last_seen,
        };
        let s = decide(&facts);
        write_local(db, dev, local_first, last_seen.max(n));
        s
    }
}

/// Recompute and act on a change: pause everything on lock, restart the queue on unlock.
pub fn apply(eng: &Arc<Engine>) -> Status {
    let new = License::compute(&eng.db, &eng.license.dev);
    let old = std::mem::replace(&mut *eng.license.status.lock().unwrap(), new.clone());
    if old.state != new.state || old.reason != new.reason {
        if !new.unlocked() {
            eng.lock_down();
        } else if !old.unlocked() {
            eng.kick();
        }
        let _ = eng.app.emit("license", &new);
        eng.changed();
    }
    new
}

fn server() -> String {
    std::env::var("HAUL_LICENSE_SERVER").unwrap_or_else(|_| SERVER.to_string()).trim_end_matches('/').to_string()
}

async fn post(path: &str, body: Value) -> Result<(u16, Value, Option<u64>), String> {
    // 60s timeout allows free-tier hosts (e.g. Render Free) to finish waking from cold start.
    let c = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("Haul/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let r = c.post(format!("{}{path}", server())).json(&body).send().await.map_err(|_| "offline".to_string())?;
    let code = r.status().as_u16();
    let wait = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
    let v = r.json::<Value>().await.unwrap_or(Value::Null);
    Ok((code, v, wait))
}

/// Online upkeep: anchor the trial with the server, refresh a license that is due.
/// Offline it does nothing; the offline rules above still hold.
pub async fn sync(eng: &Arc<Engine>) {
    let dev = eng.license.dev.clone();
    let n = now();
    if token_for(eng.db.setting(K_TRIAL), "trial", &dev).is_none() && token_for(eng.db.setting(K_LICENSE), "license", &dev).is_none() {
        let (first, _) = read_local(&eng.db, &dev, n);
        if let Ok((200, v, _)) = post("/v1/trial/start", serde_json::json!({"device_hash": dev, "first_run": first, "app_ver": env!("CARGO_PKG_VERSION")})).await {
            if let Some(t) = v["token"].as_str().filter(|t| token_for(Some(t.to_string()), "trial", &dev).is_some()) {
                let _ = eng.db.set_setting(K_TRIAL, t);
            }
        }
    }
    if let Some(l) = token_for(eng.db.setting(K_LICENSE), "license", &dev) {
        // an ended year is checked every tick, so a renewal unlocks Haul within 10 minutes
        let ended = l["expires"].as_i64().is_some_and(|e| n >= e);
        if ended || n > l["refresh_after"].as_i64().unwrap_or(0) {
            match post("/v1/refresh", serde_json::json!({"token": eng.db.setting(K_LICENSE), "app_ver": env!("CARGO_PKG_VERSION")})).await {
                Ok((200, v, _)) => {
                    if let Some(t) = v["token"].as_str().filter(|t| token_for(Some(t.to_string()), "license", &dev).is_some()) {
                        let _ = eng.db.set_setting(K_LICENSE, t);
                    }
                }
                Ok((403, _, _)) => {
                    let _ = eng.db.set_setting(K_REVOKED, "1");
                }
                _ => {}
            }
        }
    }
    apply(eng);
}

/// Checks the license every 10 minutes for as long as Haul runs.
pub fn spawn(eng: Arc<Engine>) {
    tauri::async_runtime::spawn(async move {
        loop {
            sync(&eng).await;
            tokio::time::sleep(TICK).await;
        }
    });
}

pub async fn activate(eng: &Arc<Engine>, key: &str) -> Result<Status, String> {
    let norm = normalize(key).ok_or("That key isn't typed right. Check it and try again.")?;
    let dev = eng.license.dev.clone();
    let body = serde_json::json!({"key": norm, "device_hash": dev, "app_ver": env!("CARGO_PKG_VERSION")});
    let (code, v, wait) = post("/v1/activate", body)
        .await
        .map_err(|_| "Haul needs an internet connection to activate. Check your connection and try again.".to_string())?;
    match (code, v["error"].as_str()) {
        (200, _) => {
            let t = v["token"].as_str().unwrap_or_default();
            if token_for(Some(t.to_string()), "license", &dev).is_none() {
                return Err("The license server's answer could not be verified.".into());
            }
            eng.db.set_setting(K_LICENSE, t).map_err(|e| e.to_string())?;
            let _ = eng.db.set_setting(K_REVOKED, "0");
            Ok(apply(eng))
        }
        (403, Some("expired")) => Err("This key's year is over. Renew your Haul license, then try again.".into()),
        (409, _) => Err("This key is already in use on another PC. Deactivate it there first, or contact support.".into()),
        (429, _) => Err(format!("Too many tries. Wait {} seconds and try again.", wait.unwrap_or(60))),
        (400, Some("invalid")) => Err("This key isn't valid.".into()),
        _ => Err("The license server had a problem. Try again in a few minutes.".into()),
    }
}

/// Sends the buyer's email and payment details to the seller, who emails a key back.
pub async fn request_key(eng: &Arc<Engine>, email: &str, payment: &str, trx_id: &str, sender: &str) -> Result<(), String> {
    let body = serde_json::json!({
        "email": email.trim(), "payment": payment, "trx_id": trx_id.trim(),
        "sender": sender.trim(), "device_hash": eng.license.dev,
    });
    let (code, v, wait) = post("/v1/key-request", body)
        .await
        .map_err(|_| "Haul needs an internet connection to send this. Check your connection and try again.".to_string())?;
    match (code, v["error"].as_str()) {
        (200, _) => Ok(()),
        (400, Some("bad_email")) => Err("That email address doesn't look right.".into()),
        (400, Some("bad_trx")) => Err("Check the transaction ID: letters and numbers only, as shown in your bKash / Nagad app.".into()),
        (400, Some("bad_sender")) => Err("Check the number you paid from: digits only.".into()),
        (409, _) => Err("A request with this transaction ID was already sent. Your key is on its way; message us on WhatsApp if it's late.".into()),
        (429, _) => Err(format!("Too many requests. Wait {} minutes and try again.", wait.unwrap_or(600).div_ceil(60))),
        _ => Err("The server had a problem. Try again in a few minutes, or message us on WhatsApp.".into()),
    }
}

/// Frees this PC's activation so the key can be used on another one.
pub async fn deactivate(eng: &Arc<Engine>) -> Result<Status, String> {
    let t = eng.db.setting(K_LICENSE).ok_or("This PC isn't activated.")?;
    match post("/v1/deactivate", serde_json::json!({"token": t})).await {
        Ok((200, _, _)) => {
            let _ = eng.db.set_setting(K_LICENSE, "");
            Ok(apply(eng))
        }
        Ok((429, _, w)) => Err(format!("Too many tries. Wait {} seconds and try again.", w.unwrap_or(60))),
        Err(_) => Err("Haul needs an internet connection to deactivate.".into()),
        _ => Err("The license server had a problem. Try again in a few minutes.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(now: i64) -> Facts {
        Facts { now, license: None, revoked: false, trial: None, local_first: 1_000_000, last_seen: 1_000_000 }
    }

    #[test]
    fn trial_runs_three_days_then_locks() {
        let t0 = 1_000_000;
        assert_eq!(decide(&facts(t0 + TRIAL_SECS - 1)).state, "trial");
        let s = decide(&facts(t0 + TRIAL_SECS));
        assert_eq!((s.state, s.reason), ("locked", Some("trial_over")));
    }

    #[test]
    fn server_trial_start_wins_when_earlier() {
        let mut f = facts(1_000_000 + 3600);
        f.trial = Some((1_000_000 - TRIAL_SECS, 1_000_000)); // reinstalled after the old trial ended
        assert_eq!(decide(&f).reason, Some("trial_over"));
    }

    #[test]
    fn clock_moved_back_locks() {
        let mut f = facts(1_000_000);
        f.last_seen = 1_000_000 + 2 * 3600;
        assert_eq!(decide(&f).reason, Some("clock"));
        f.last_seen = 1_000_000 + 60; // small drift is fine
        assert_eq!(decide(&f).state, "trial");
    }

    #[test]
    fn license_unlocks_until_grace_runs_out() {
        let mut f = facts(1_000_000 + 10 * TRIAL_SECS);
        f.license = Some(serde_json::json!({"plan": "lifetime", "refresh_after": f.now}));
        assert_eq!(decide(&f).state, "active");
        f.now += GRACE_SECS + 1;
        assert_eq!(decide(&f).reason, Some("refresh_needed"));
        f.now -= GRACE_SECS + 1;
        f.revoked = true;
        assert_eq!(decide(&f).reason, Some("revoked"));
    }

    #[test]
    fn one_year_license_ends() {
        let mut f = facts(2_000_000);
        f.last_seen = f.now;
        f.license = Some(serde_json::json!({"plan": "1year", "refresh_after": f.now + 10, "expires": f.now + 100}));
        let s = decide(&f);
        assert_eq!((s.state, s.expires_at), ("active", Some(f.now + 100)));
        f.now += 100;
        assert_eq!(decide(&f).reason, Some("expired"));
        f.now -= 3600; // clock moved back to before the end
        assert_eq!(decide(&f).reason, Some("clock"));
    }

    #[test]
    fn sealed_record_detects_edits() {
        let dev = "ab".repeat(32);
        let s = seal(&dev, 100, 200);
        assert_eq!(unseal(&dev, &s), Some((100, 200)));
        assert_eq!(unseal(&dev, &s.replacen("100", "900", 1)), None);
        assert_eq!(unseal(&"cd".repeat(32), &s), None);
    }

    #[test]
    fn typo_check() {
        assert!(normalize("HAUL-00000-00000-00000-00000-00000-00001").is_none());
    }
}
