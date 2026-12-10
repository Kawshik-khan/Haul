# Haul — 3-Day Trial + Activation Key System Design

> Status: **implemented** 2026-12-10; UI lock screen browser-e mock diye check kora (light + dark). Date: 2026-12-10.
>
> **Ja design theke alada hoyeche:**
> - Server DB **SQLite** (`license-server/`, rusqlite, ek writer mutex + `BEGIN IMMEDIATE`), Postgres na — ek server-e jothesto, local-e test kora jay. Beshi instance lagle Postgres-e niye jete hobe (schema eki).
> - Key: **29 random symbol (145 bit) + 1 Luhn mod 32 check symbol** = `HAUL-` + 6×5 group. Hash = `HMAC-SHA256(pepper, normalized key)` (pepper default-e on).
> - Offline trial record: SQLite settings `lic_local`, `HKCU\Software\HaulState` (value `t`), `%LOCALAPPDATA%\HaulState\t` file — install folder ar installer-er registry key-er baire, jate uninstall korle muche na jay.
> - Ekdom notun data folder-e first launch-e server token asha porjonto (~1 s) local record diye decide hoy; token ekbar store hole protiti launch-e shathe shathe lock.
> - Plans: **1 year, 100 tk** (default) and lifetime. The year starts at first activation (`license_keys.expires_at`); the license token carries `expires`, the app locks with reason `expired` when it passes and re-checks every 10 minutes, so an admin **Renew +1 year** unlocks it without a new key. Replace keeps the end date.
> - Admin panel website at `/admin/` (`license-server/src/admin.rs` + `license-server/admin/`): token sign-in, key making, free/revoke/replace, audit log. Design: `docs/admin-panel-design/`.
> - Code: `license-server/src/{keys,store,api,token,admin,main}.rs`, app `src-tauri/src/license.rs`, gate `engine.rs`/`bridge.rs`, UI `ui/app.js` + `index.html` + `styles.css`.
> Scope: Haul Windows app (Tauri 2 + Rust, `haul-app/`) + ekta choto license server.

---

## 1. Requirements

### Functional
1. User install korar por **first run theke 72 ghonta (3 din)** app puro chalabe (trial).
2. 3 din por app **auto lock** hobe: notun download, resume, extension bridge — sob bondho. Shudhu activation screen khola thakbe.
3. User ekta **activation key** dile app server-e verify kore **unlock** hobe, chirodin (ba plan onujayi).
4. Key gulo **server-side random**:
   - CSPRNG diye generate, **kom-pokkhe 128 bit**.
   - DB-te shudhu **SHA-256 hash** thakbe, plaintext key kokhono store hobe na.
   - App key server-e pathabe → server hash check korbe → key **used mark** korbe + **device-er sathe bind** korbe.
   - Activation endpoint **rate-limited**: 5 try / IP / minute.
5. Ek key ek device (default `max_devices = 1`); admin chaile reset / transfer korte parbe.

### Non-functional
| Item | Target |
|---|---|
| Security | Key guess kora infeasible (2¹²⁸ space + rate limit); DB leak hole-o key paowa jabe na |
| Offline | Activation-er por app **offline-e cholbe** (signed license token diye) |
| Latency | Activation < 1 s; startup-e license check local (network lagbe na) |
| Scale | Hajar-lakh user porjonto ekta choto server (activation khub kom ghote) |
| Cost | Free/low tier e chalano jay (1 small VM/container + Postgres) |

### Constraints / assumptions
- Ekjon developer, existing stack Rust (`axum`, `sha2`, `rand`, `reqwest` already `Cargo.toml`-e ache) — server-o Rust/axum e likha shohoj.
- Windows-only client.
- **Honest limit:** client-side lock ke binary patch kore crack kora shombhob. Ei design **key guess, key share, trial reset** atkay — determined cracker ke na. Oita atkate gele cost onek beshi, worth na.

---

## 2. High-Level Design

```
 ┌──────────────────────── User PC (Haul app) ────────────────────────┐
 │                                                                    │
 │  UI (ui/app.js)                     Rust backend (src-tauri)       │
 │  ┌──────────────────┐   invoke    ┌──────────────────────────────┐ │
 │  │ Trial banner     │────────────▶│ license.rs                   │ │
 │  │ Lock screen      │◀────────────│  - trial state (signed)      │ │
 │  │ Key input        │   status    │  - license token verify      │ │
 │  └──────────────────┘             │    (Ed25519 public key)      │ │
 │                                   │  - clock-rollback detect     │ │
 │  engine.rs / bridge.rs  ◀── gate ─│  - is_unlocked()             │ │
 │  (add/resume/extension)           └──────────────┬───────────────┘ │
 └──────────────────────────────────────────────────┼─────────────────┘
                                                    │ HTTPS (TLS)
                                                    ▼
 ┌──────────────────────── License Server (axum) ─────────────────────┐
 │  Rate limiter (5/min/IP, per-device, global)                       │
 │  POST /v1/trial/start     POST /v1/activate                        │
 │  POST /v1/refresh         POST /v1/deactivate                      │
 │  Signer: Ed25519 private key (env/secret store, kokhono client-e na)│
 └──────────────┬─────────────────────────────────────────────────────┘
                ▼
        ┌───────────────┐        ┌──────────────────────────────┐
        │  Postgres     │        │ Admin CLI / payment webhook  │
        │  key_hash only│◀───────│ generate keys, email buyer   │
        └───────────────┘        └──────────────────────────────┘
```

### Duita token, duita kaj
| Token | Ke sign kore | Ki bole | Keno |
|---|---|---|---|
| **Trial token** | Server (Ed25519) | `device_hash`, `trial_started_at`, `trial_expires_at` | Reinstall / data mucche trial reset atkate — server device mone rakhe |
| **License token** | Server (Ed25519) | `license_id`, `device_hash`, `plan`, `issued_at`, `refresh_after` | Activation-er por offline unlock; app public key diye verify kore |

App-e shudhu **public key** embed thakbe. Token edit korle signature fail → lock.

---

## 3. Deep Dive

### 3.1 Key generation (server / admin CLI)

```rust
use rand::{rngs::OsRng, RngCore};
use sha2::{Sha256, Digest};

fn new_key() -> (String /*plaintext, show once*/, [u8; 32] /*store*/) {
    let mut raw = [0u8; 16];               // 128 bit, OS CSPRNG
    OsRng.fill_bytes(&mut raw);
    let body = crockford_base32(&raw);     // 26 char, O/0 I/1 confusion nai
    let check = crc_char(&body);           // 1 char typo-check (security na, UX)
    let key = format!("HAUL-{}", group5(&(body + &check))); // HAUL-XXXXX-XXXXX-...
    let hash = Sha256::digest(normalize(&key).as_bytes()).into();
    (key, hash)
}
```

- `normalize()`: uppercase, dash/space bad, `O→0`, `I/L→1` — user je bhabei type koruk eki hash.
- **Plain SHA-256 kano thik:** key gulo 128-bit random, tai rainbow table / brute force kaj kore na; bcrypt/argon2 lagbe na. (Password hole lagto, key-te na.)
- Optional hardening: `HMAC-SHA256(pepper, key)` — pepper server env-e. DB dump + pepper chara hash-o kaje ashbe na. Shohoj, recommended.
- Checksum char ta **client-e** check hoy: typo hole server-e na pathiyei "key ta abar check korun" — rate-limit budget nosto hoy na.
- Plaintext key shudhu **ekbar** dekhano / email kora hoy; kothao log hoy na.

### 3.2 Device ID

```
device_hash = SHA-256( "haul-device-v1" || MachineGuid )
MachineGuid = HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid
```
- Raw machine ID kokhono server-e jay na (privacy).
- Windows reinstall korle MachineGuid bodlay → oi case e admin reset / self-service deactivate.

### 3.3 Trial flow (3 din)

```
First launch
  │
  ├─ local trial token ache + signature valid? ──yes──▶ expiry check
  │
  └─ no ─▶ POST /v1/trial/start {device_hash}
             server: trials table-e device_hash thakle PURANO started_at-i ferot
                     (reinstall korle trial reset hoy na)
                     na thakle insert started_at = now()
             ◀─ signed trial token
           │
           └─ offline? ─▶ local fallback: first_run_at = now, HMAC kore
                          3 jaygay rakho (SQLite settings, HKCU registry,
                          %LOCALAPPDATA%\Haul\.t); online hole server-e sync
```

**Expiry check (protiti launch + protiti 10 min):**
```
now        = system clock
last_seen  = max(local stored last_seen)       // protibar update hoy
if now + 10min < last_seen   → CLOCK ROLLBACK  → lock
if now >= trial_expires_at   → TRIAL OVER      → lock
else                         → unlocked, banner: "Trial: 1d 7h baki"
```
- Clock pichone ghurie trial baranor try dhora pore.
- Server time token-e thake, tai online thakle server time-i truth.

### 3.4 Activation flow

```
App                                   Server
 │ user key type kore                  │
 │ normalize + checksum ok?            │
 │ POST /v1/activate ─────────────────▶│ 1. rate limit (IP, device)  → 429
 │ {key, device_hash, app_ver}         │ 2. h = SHA256(normalize(key))
 │                                     │ 3. BEGIN;
 │                                     │    SELECT ... FROM license_keys
 │                                     │      WHERE key_hash = h FOR UPDATE
 │                                     │    - nai / revoked → 400 invalid
 │                                     │    - eki device-e already bound
 │                                     │        → idempotent, token abar dao
 │                                     │    - active devices >= max_devices
 │                                     │        → 409 already_used
 │                                     │    - INSERT activations(...)
 │                                     │      UPDATE license_keys
 │                                     │        SET status='used', used_at=now()
 │                                     │    COMMIT;
 │                                     │ 4. sign license token (Ed25519)
 │◀──────────────────── 200 {token} ───│ 5. audit log
 │ verify sig with embedded pubkey     │
 │ store token (SQLite settings)       │
 │ unlock engine + UI                  │
```

- `FOR UPDATE` row lock: duita device eki key eki shomoy dile race hoy na.
- Error message **uniform**: "invalid" vs "exists but revoked" alada kore bola hoy na beshi — attacker ke hint dewa na. Shudhu `already_used` alada (genuine user-er dorkar).
- Lookup indexed hash diye, tai timing attack-er proshno nai.

### 3.5 License token format

```json
{
  "v": 1,
  "lid": "lic_8f2c...",
  "dev": "<device_hash hex>",
  "plan": "lifetime",
  "iat": 1765324800,
  "refresh_after": 1767916800
}
```
Encoding: `base64url(payload) + "." + base64url(ed25519_sig)`.

App startup-e:
1. Signature verify (public key embedded, `ed25519-dalek` crate).
2. `dev == local device_hash`? Na hole lock (anno PC theke copy kora token).
3. `now > refresh_after` hole background-e `POST /v1/refresh` (revoke check). Fail/offline hole **30 din grace**, tarpor online lagbe. Revoked hole lock.

### 3.6 Lock enforcement (app-er bhitore)

UI-te shudhu overlay dile DevTools/JS diye shoranoo jay — tai gate **Rust-e**:

```rust
// license.rs
pub fn is_unlocked(state: &LicenseState) -> bool { ... }

// lib.rs commands
#[tauri::command] fn add(...)       -> Result<_, String> { require_unlocked()?; ... }
#[tauri::command] fn resume(...)    -> ... { require_unlocked()?; ... }
#[tauri::command] fn start_now(...) -> ... { require_unlocked()?; ... }
// bridge.rs: extension request → 403 "locked" jodi locked
// engine: lock hole cholomaan download gulo pause (data harabe na)
```

Locked obosthay **ja cholbe**: list dekha, already-downloaded file open, settings, activation screen. **Ja cholbe na**: add, resume, start_now, extension capture, video/torrent start.

Notun Tauri commands:
| Command | Kaj |
|---|---|
| `license_status` | `{state: trial\|active\|locked, reason, trial_ends_at}` |
| `activate(key)` | server call → token store → status ferot |
| `deactivate()` | server-e device unbind (PC bodlanor age) |

### 3.7 Server API

| Endpoint | Body | Response | Rate limit |
|---|---|---|---|
| `POST /v1/trial/start` | `{device_hash}` | `{trial_token}` | 10/min/IP |
| `POST /v1/activate` | `{key, device_hash, app_ver}` | `200 {license_token}` / `400 invalid` / `409 already_used` / `429` | **5/min/IP**, 20/day/device |
| `POST /v1/refresh` | `{license_token}` | `{license_token}` / `403 revoked` | 30/min/IP |
| `POST /v1/deactivate` | `{license_token}` | `204` | 5/min/IP |
| Admin (auth, internal) | generate / revoke / reset | — | — |

`429` response-e `Retry-After` header.

### 3.8 Data model (Postgres)

```sql
CREATE TABLE license_keys (
  id           BIGSERIAL PRIMARY KEY,
  key_hash     BYTEA NOT NULL UNIQUE,          -- SHA-256 / HMAC, 32 byte
  status       TEXT  NOT NULL DEFAULT 'unused',-- unused | used | revoked
  plan         TEXT  NOT NULL DEFAULT 'lifetime',
  max_devices  INT   NOT NULL DEFAULT 1,
  order_ref    TEXT,                           -- payment/order id, plaintext key na
  created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  used_at      TIMESTAMPTZ,
  revoked_at   TIMESTAMPTZ
);

CREATE TABLE activations (
  id             BIGSERIAL PRIMARY KEY,
  key_id         BIGINT NOT NULL REFERENCES license_keys(id),
  device_hash    BYTEA  NOT NULL,
  activated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  last_refresh   TIMESTAMPTZ,
  deactivated_at TIMESTAMPTZ,
  UNIQUE (key_id, device_hash)
);

CREATE TABLE trials (
  device_hash  BYTEA PRIMARY KEY,
  started_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
  expires_at   TIMESTAMPTZ NOT NULL
);

CREATE TABLE audit_log (
  id         BIGSERIAL PRIMARY KEY,
  at         TIMESTAMPTZ NOT NULL DEFAULT now(),
  event      TEXT NOT NULL,          -- activate_ok | activate_fail | rate_limited | revoke ...
  key_id     BIGINT,
  device_hash BYTEA,
  ip_hash    BYTEA                   -- raw IP na, SHA-256(ip||daily_salt)
);
```

### 3.9 Rate limiting

- **Layer 1 — per IP:** token bucket, 5 req/min on `/v1/activate`. Single instance hole in-memory (`governor` crate / `tower_governor`); multiple instance hole Redis (`INCR` + `EXPIRE`).
- **Layer 2 — per device_hash:** 20 fail/din → 24h block (IP rotate kore attack atkay).
- **Layer 3 — global alarm:** 1 ghontay fail > N (e.g. 500) hole alert — distributed guessing attack-er signal.
- Math: 2¹²⁸ key, dhoro 10⁶ valid key → ekta valid key hit korar probability per guess ≈ 10⁶/3.4×10³⁸ ≈ 3×10⁻³³. 5/min hole lakh botnet-o mohabishwer boyosh-e paarbe na.

### 3.10 Key delivery

```
Payment provider webhook ──▶ server: new_key() ──▶ INSERT key_hash
                                    └──▶ plaintext key buyer-ke email (ekbar)
Ba: admin CLI `haul-license gen --count 50 --plan lifetime` → CSV (offline reseller-er jonno)
```
CSV/email-er por plaintext memory theke drop. Buyer key haralе: order_ref diye **notun key issue + puranota revoke** (purano hash theke key ber kora jay na — eta intended).

### 3.11 Error handling (client)

| Situation | UX |
|---|---|
| Typo (checksum fail) | Inline: "Key ta thik moto lekha hoy nai" — server call nai |
| `400 invalid` | "Ei key ta valid na" |
| `409 already_used` | "Key ta onno PC-te use hocche. Shei PC theke Deactivate korun ba support-e jogajog korun" |
| `429` | "Onek bar try hoyeche, {Retry-After} sec por abar try korun" |
| Network fail | "Internet connection lagbe activation-er jonno" + Retry; trial baki thakle app cholte thake |
| Server 5xx | Exponential backoff 1s→2s→4s (max 3), tarpor message |

---

## 4. Scale & Reliability

- **Load:** 10k sale/mash ≈ 0.004 activation/sec. Refresh mashe ekbar/device. Ekta 256 MB container + managed Postgres (Neon/Supabase free tier) jothesto.
- **Server down hole:** already-activated user-ra **affected na** (offline token + 30 din grace). Shudhu notun activation/trial-start atke jay — trial-start offline fallback ache.
- **Key-signing secret:** Ed25519 private key env/secret manager-e; backup offline. Haralе sob notun token invalid — tai `kid` (key id) field rakho, rotate korle app update-e notun public key add.
- **Monitoring:** activate success/fail rate, 429 count, p95 latency, 5xx; global-fail alert (3.9).
- **Backup:** Postgres daily backup — `license_keys` haralе paid user-ra refresh-e fail korbe.

---

## 5. Trade-offs

| Decision | Pro | Con | Keno nilam |
|---|---|---|---|
| Server-side random key (vs offline signed key) | Strongest, revoke kora jay, share dhora pore | Activation-e internet lagbe | User requirement; Haul download manager, internet already lage |
| Plain SHA-256 (+ optional pepper) vs argon2 | Fast, shohoj | — (high-entropy key-e argon2-er labh nai) | Correct choice for random keys |
| Signed token offline verify vs protibar server check | Offline cholbe, server down hole-o OK | Revoke ~30 din deri te kaje lage | UX + reliability beshi gurutto |
| Server-anchored trial vs shudhu local | Reinstall-e trial reset hoy na | First run-e network call | Local fallback rakhe offline user-o cholbe |
| Rust-side gate vs UI overlay | DevTools diye bypass kora jay na | Ektu beshi code | Must |
| Device = MachineGuid | Stable, admin lage na | Windows reinstall-e bodlay | Self-service deactivate + admin reset diye cover |
| Anti-tamper/obfuscation **na** | Shohoj, maintainable | Binary patch kore crack shombhob | Cost ≫ benefit at this stage |

---

## 6. Implementation plan (choto choto step)

1. **Server:** axum crate `license-server/` — schema, `new_key` CLI, `/v1/activate`, `/v1/trial/start`, rate limiter, Ed25519 signing.
2. **Client `license.rs`:** device_hash, token verify (`ed25519-dalek`), trial state + rollback detect, `is_unlocked()`.
3. **Gate:** `add / resume / start_now` + `bridge.rs` + engine pause-on-lock.
4. **UI:** trial banner, lock screen, key input + error states.
5. `/v1/refresh`, `/v1/deactivate`, admin revoke/reset.
6. Payment webhook → auto key email.
7. Test: clock rollback, reinstall, offline, eki key 2 device race, 6th try → 429, tampered token.

## 7. Revisit as it grows

- Subscription plan lagle `plan` + `expires_at` token-e, refresh-e renew.
- Multi-device plan (`max_devices > 1`) + user account / dashboard (device list, self-deactivate).
- Offline activation (air-gapped PC): challenge–response file (device_hash → server → signed token file).
- Crack beshi hole: code-signing check, integrity hash, critical logic-er kichu ongsho server-side.
- Multiple server instance hole rate limiter Redis-e move.
