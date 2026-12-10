# haul-license

The server behind Haul's 3-day trial and activation keys. The design is in [docs/activation-system-design.md](../docs/activation-system-design.md).

## First-time setup

```
cargo build --release
haul-license keygen        # writes secrets/signing.key + secrets/pepper.key, prints the public key
```

Keep the `secrets/` folder private and backed up: losing `pepper.key` makes every issued key useless, and losing `signing.key` invalidates every token.

Build the app for release with the production values:

```
HAUL_LICENSE_PUBKEY=<printed public key>  HAUL_LICENSE_SERVER=https://license.your-domain  cargo tauri build
```

Without them, the app uses the dev key in `license.rs` and `http://127.0.0.1:8787`.

## Plans

- **1 year (100 tk)**, the default. The year starts when the buyer first activates the key, not when the key is made. When it ends the app locks and says the year is over. To renew, the buyer pays again and you press **Renew +1 year** on the license in the admin panel: a year is added from the old end date (or from today, if it already ran out). The app picks it up on its own within 10 minutes, with no new key. **Replace key** on a 1-year license keeps the end date, so a replaced key gets no extra time.
- **Lifetime**: never ends.

## Admin panel

A website at `/admin/` on the same server, to make keys, free PCs, revoke, replace lost keys and read the audit log.

```
haul-license admin-token      # prints a sign-in token once; run again to replace it (the old one stops working)
```

Open `https://license.your-domain/admin/` and paste the token. A sign-in lasts 12 hours, in an HttpOnly, SameSite=Strict, Secure cookie; restarting the server signs everyone out. Sign-in is limited to 5 tries a minute per IP, and every try is in the audit log. Changes also need an `X-Haul-Admin` header the page sends, so another site can't trigger them.

Serve it over HTTPS only: the cookie is `Secure`, so over plain http browsers keep it only on `localhost`. For a local test on another host name, `HAUL_ADMIN_INSECURE_COOKIE=1` drops `Secure`; never set it in production. The page's files are built into the binary (`admin/`), so there is nothing else to deploy.

## Keys from the command line

```
haul-license gen --count 10 --order ORDER-123   # 1-year keys (the default); each key is printed once; only its hash is kept
haul-license gen --plan lifetime --order ORDER-124
haul-license revoke HAUL-XXXXX-...                              # stops working at the next refresh
haul-license reset  HAUL-XXXXX-...                              # frees its device(s), e.g. after a Windows reinstall
```

## Run

```
HAUL_LICENSE_BIND=0.0.0.0:8787 haul-license serve
```

Put it behind HTTPS (Caddy or nginx). Behind your own proxy, set `TRUST_PROXY=1` so the rate limit uses the real client IP. Other settings: `HAUL_SECRETS_DIR`, `HAUL_LICENSE_DB`.

| Endpoint | Limit |
|---|---|
| `POST /v1/trial/start` | 10/min/IP |
| `POST /v1/activate` | 5/min/IP, 20 failed tries/day/device |
| `POST /v1/refresh` | 30/min/IP |
| `POST /v1/deactivate` | 5/min/IP |
| `POST /v1/key-request` | 5 per 10 min/IP, 5/day/device; one open request per transaction ID |

`/v1/key-request` is the "email me my key" form on Haul's price page: the buyer's email,
payment method, transaction ID and (optionally) the number they paid from. It makes no key.
The request shows up under **Key requests** in the admin panel, where **Make key & email**
makes a 1-year, 1-PC key and opens a ready email to the buyer in your mail app.

## Deploy on Render

`render.yaml` (repo root) and `license-server/Dockerfile` set up one web service with a 1 GB persistent disk.

1. **On your PC, make the secrets once** (skip a step if the file already exists; never make new `signing.key`/`pepper.key` after keys are sold, or every key and token stops working):
   ```
   haul-license keygen          # secrets/signing.key, secrets/pepper.key
   haul-license admin-token     # prints the admin token once, writes secrets/admin.hash
   haul-license pubkey          # the public key to build the app with
   ```
   Keep a backup of `secrets/` somewhere safe and private (a password manager). It is in `.gitignore`: never commit it.
2. **Push the repo to GitHub.** In Render: **New > Blueprint**, pick the repo. It reads `render.yaml` and creates `haul-license` on the **Starter** plan (a persistent disk needs a paid plan; about $7.25 a month with the 1 GB disk).
3. **Add the secrets:** service > **Environment > Secret Files**, add `signing.key`, `pepper.key` and `admin.hash`, each with the content of the file of that name in `secrets/`. Render puts them in `/etc/secrets`. Then **Manual Deploy**.
4. **Check it:** `https://haul-license.onrender.com/health` says `ok`. Sign in at `/admin/`, then open `/admin/api/me`: `seen.client_ip` must be your own public IP. If it shows another address (Render's proxy), set `TRUST_PROXY_HOPS` to `2` and redeploy; otherwise every buyer would share one rate limit.
5. **Build the app against it:**
   ```
   $env:HAUL_LICENSE_SERVER = "https://haul-license.onrender.com"
   $env:HAUL_LICENSE_PUBKEY = "<output of haul-license pubkey>"
   ```
   then build the installer as usual. A custom domain (Render > Settings > Custom Domains) can come later, but the app has the address built in, so pick it before you ship.

Notes:
- The service runs as one instance (a disk can't be shared), which the in-memory rate limits and admin sign-ins need anyway. A deploy restarts it: a few seconds offline (the app copes: it works offline) and you sign in to the admin panel again.
- **Back up the database**: Render snapshots disks daily; you can also download `/var/data/license.db` from the service's Shell. If it is lost, activated PCs keep working, but you can't see or manage licenses and unused keys stop working.
- To replace the admin token: run `haul-license admin-token` on your PC, update the `admin.hash` secret file, redeploy.
