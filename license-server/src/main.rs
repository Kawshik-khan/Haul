//! haul-license: the server behind Haul's 3-day trial and activation keys,
//! plus the admin commands that make and manage keys.
//!
//! Environment:
//!   DATABASE_URL       PostgreSQL URL (e.g. Neon or Supabase); when unset, uses local SQLite
//!   HAUL_LICENSE_DB    SQLite file when DATABASE_URL is unset (default ./license.db)
//!   HAUL_SECRETS_DIR   folder with signing.key, pepper.key, admin.hash (default ./secrets)
//!   HAUL_SIGNING_KEY   optional 64-hex Ed25519 private key (overrides secrets/signing.key)
//!   HAUL_PEPPER_KEY    optional 64-hex HMAC pepper (overrides secrets/pepper.key)
//!   HAUL_ADMIN_HASH    optional admin token SHA-256 hex (overrides secrets/admin.hash)
//!   HAUL_LICENSE_BIND  listen address (default 127.0.0.1:8787)
//!   TRUST_PROXY=1      take the client IP from X-Forwarded-For (only behind your own proxy)
//!   TRUST_PROXY_HOPS=N how many proxies append to X-Forwarded-For (default 1); check with /admin/api/me

mod admin;
mod api;
mod keys;
mod pg;
mod store;
mod token;

use anyhow::{bail, Context, Result};
use ed25519_dalek::SigningKey;
use rand::{rngs::OsRng, RngCore};
use std::{env, net::SocketAddr, path::PathBuf, sync::Arc};

const USAGE: &str = "haul-license <command>

  keygen                                   make signing.key + pepper.key, print the public key for the app
  pubkey                                   print the public key again
  gen [--count N] [--plan 1year|lifetime] [--max-devices M] [--order REF]   (default 1year)
                                           make keys; each is printed once and only its hash is kept
  revoke <KEY>                             the key stops working (on the next refresh)
  reset <KEY>                              free every device bound to the key
  admin-token                              make a new admin panel sign-in token (the old one stops working)
  serve                                    run the HTTP API and the admin panel at /admin/";

/// 0 unless TRUST_PROXY=1; then TRUST_PROXY_HOPS (default 1).
fn proxy_hops() -> usize {
    if !env::var("TRUST_PROXY").is_ok_and(|v| v == "1") {
        return 0;
    }
    env::var("TRUST_PROXY_HOPS").ok().and_then(|v| v.parse().ok()).filter(|&n| n >= 1).unwrap_or(1)
}

fn secrets_dir() -> PathBuf {
    PathBuf::from(env::var("HAUL_SECRETS_DIR").unwrap_or_else(|_| "secrets".into()))
}

fn read_secret(name: &str, env_key: &str) -> Result<[u8; 32]> {
    let s = match env::var(env_key).ok().filter(|v| !v.trim().is_empty()) {
        Some(v) => v,
        None => {
            let p = secrets_dir().join(name);
            std::fs::read_to_string(&p)
                .with_context(|| format!("can't read {} and {env_key} is not set (run `haul-license keygen` first)", p.display()))?
        }
    };
    hex::decode(s.trim())?.try_into().map_err(|_| anyhow::anyhow!("{name} is not 32 bytes of hex"))
}

fn signer() -> Result<SigningKey> {
    Ok(SigningKey::from_bytes(&read_secret("signing.key", "HAUL_SIGNING_KEY")?))
}

async fn open_store() -> Result<store::Store> {
    store::Store::connect().await
}

fn keygen() -> Result<()> {
    let dir = secrets_dir();
    std::fs::create_dir_all(&dir)?;
    for name in ["signing.key", "pepper.key"] {
        let p = dir.join(name);
        if p.exists() {
            bail!("{} already exists; refusing to overwrite it (every issued key and token depends on it)", p.display());
        }
    }
    for name in ["signing.key", "pepper.key"] {
        let mut b = [0u8; 32];
        OsRng.fill_bytes(&mut b);
        std::fs::write(dir.join(name), hex::encode(b))?;
    }
    println!("Secrets written to {}. Keep them private and backed up.", dir.display());
    pubkey()
}

fn pubkey() -> Result<()> {
    println!("Public key for the app (HAUL_LICENSE_PUBKEY):\n{}", hex::encode(signer()?.verifying_key().to_bytes()));
    Ok(())
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

async fn gen(args: &[String]) -> Result<()> {
    let count: usize = flag(args, "--count").map_or(Ok(1), |v| v.parse())?;
    let plan = flag(args, "--plan").unwrap_or_else(|| "1year".into());
    let max_devices: i64 = flag(args, "--max-devices").map_or(Ok(1), |v| v.parse())?;
    let order = flag(args, "--order");
    if count == 0 || count > 10_000 || max_devices < 1 {
        bail!("--count must be 1..10000 and --max-devices at least 1");
    }
    let pepper = read_secret("pepper.key", "HAUL_PEPPER_KEY")?;
    let st = open_store().await?;
    for (k, id) in keys::issue(&st, &pepper, &plan, max_devices, order.as_deref(), count).await? {
        st.audit("key_made", Some(id), None, "cli").await;
        println!("{k}");
    }
    eprintln!("{count} key(s), plan {plan}, {max_devices} device(s) each. These are not stored anywhere: send them now.");
    Ok(())
}

fn key_hash_arg(args: &[String]) -> Result<Vec<u8>> {
    let k = args.get(1).context("give the key")?;
    let norm = keys::normalize(k).context("that is not a well-formed Haul key")?;
    Ok(keys::hash(&read_secret("pepper.key", "HAUL_PEPPER_KEY")?, &norm))
}

async fn serve() -> Result<()> {
    let store = open_store().await?;
    let backend = store.backend();
    let app = Arc::new(api::App::new(store, signer()?, read_secret("pepper.key", "HAUL_PEPPER_KEY")?.to_vec(), proxy_hops()));
    let bind: SocketAddr = env::var("HAUL_LICENSE_BIND").unwrap_or_else(|_| "127.0.0.1:8787".into()).parse()?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!("haul-license listening on http://{bind}  (admin panel: http://{bind}/admin/, db: {backend})");
    if !admin::has_admin_hash() {
        println!("No admin token yet: run `haul-license admin-token` or set HAUL_ADMIN_HASH to sign in to the admin panel.");
    }
    axum::serve(listener, api::router(app).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(),
        Some("pubkey") => pubkey(),
        Some("gen") => gen(&args).await,
        Some("revoke") => {
            let ok = open_store().await?.revoke(&key_hash_arg(&args)?).await?;
            println!("{}", if ok { "Revoked." } else { "No such key." });
            Ok(())
        }
        Some("reset") => {
            let n = open_store().await?.reset(&key_hash_arg(&args)?).await?;
            println!("Freed {n} device(s).");
            Ok(())
        }
        Some("admin-token") => {
            let t = admin::new_admin_token()?;
            println!("Admin token (shown once; sign in at /admin/ with it):
{t}");
            Ok(())
        }
        Some("serve") => serve().await,
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}
