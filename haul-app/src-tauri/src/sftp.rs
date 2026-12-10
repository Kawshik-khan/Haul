//! SFTP downloads: `sftp://user@host:port/path/to/file`.
//!
//! Signs in with the SSH agent (Pageant), then the usual key files in `~/.ssh`, then a password
//! if one was given. The server's host key is checked against `~/.ssh/known_hosts` and Haul's own
//! list: a server seen for the first time is remembered, and a server whose key changed is
//! refused. One connection, resumed from where the unfinished file stops.
//!
//! libssh2 does the work on a plain thread and hands the bytes to the async side through a
//! channel, where the speed limit, progress and the file are handled as for any download.

use crate::{
    db::Download,
    engine::{Engine, Job, Piece, ProgressEvent},
    util,
};
use anyhow::{anyhow, bail, Context, Result};
use ssh2::{CheckResult, KnownHostFileKind, Session};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const CHUNK: usize = 256 * 1024;

enum Msg {
    Size(Option<u64>),
    Data(Vec<u8>),
    Fail(anyhow::Error),
}

struct Target {
    host: String,
    port: u16,
    user: String,
    path: String,
    password: Option<String>,
}

fn target(url: &str, headers: &HashMap<String, String>) -> Result<Target> {
    let u = url::Url::parse(url).context("This SFTP link can't be read")?;
    if u.scheme() != "sftp" {
        bail!("Not an SFTP link");
    }
    let host = u.host_str().ok_or_else(|| anyhow!("The SFTP link has no server name"))?.to_string();
    let user = match u.username() {
        "" => std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default(),
        n => percent_encoding::percent_decode_str(n).decode_utf8_lossy().into_owned(),
    };
    if user.is_empty() {
        bail!("Put the user name in the link: sftp://user@{host}/…");
    }
    let path = percent_encoding::percent_decode_str(u.path()).decode_utf8_lossy().into_owned();
    if path.is_empty() || path.ends_with('/') {
        bail!("The SFTP link points to a folder, not a file");
    }
    let password = headers
        .get(":password")
        .cloned()
        .or_else(|| u.password().map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy().into_owned()))
        .filter(|p| !p.is_empty());
    Ok(Target { host, port: u.port().unwrap_or(22), user, path, password })
}

/// Compare the server's key with what we've seen before. A new server is remembered in Haul's
/// own list; a changed key stops the download, as that is how a man-in-the-middle looks.
fn check_host(sess: &Session, t: &Target, haul_hosts: &Path) -> Result<()> {
    let (key, kind) = sess.host_key().ok_or_else(|| anyhow!("The server sent no host key"))?;
    let mut kh = sess.known_hosts()?;
    if let Some(home) = dirs::home_dir() {
        let user_file = home.join(".ssh").join("known_hosts");
        if user_file.exists() {
            let _ = kh.read_file(&user_file, KnownHostFileKind::OpenSSH);
        }
    }
    if haul_hosts.exists() {
        kh.read_file(haul_hosts, KnownHostFileKind::OpenSSH)?;
    }
    match kh.check_port(&t.host, t.port, key) {
        CheckResult::Match => Ok(()),
        CheckResult::Mismatch => bail!(
            "The key of {} is not the one seen before. Someone may be pretending to be this server, so Haul stopped. \
             If the server really changed its key, remove its line from {}",
            t.host,
            haul_hosts.display()
        ),
        CheckResult::NotFound => {
            let name = if t.port == 22 { t.host.clone() } else { format!("[{}]:{}", t.host, t.port) };
            kh.add(&name, key, "added by Haul", kind.into())?;
            if let Some(dir) = haul_hosts.parent() {
                std::fs::create_dir_all(dir)?;
            }
            kh.write_file(haul_hosts, KnownHostFileKind::OpenSSH)?;
            Ok(())
        }
        CheckResult::Failure => bail!("Could not check the server's key"),
    }
}

fn sign_in(sess: &Session, t: &Target) -> Result<()> {
    let _ = sess.userauth_agent(&t.user);
    if !sess.authenticated() {
        if let Some(home) = dirs::home_dir() {
            for k in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                let p = home.join(".ssh").join(k);
                if p.exists() && sess.userauth_pubkey_file(&t.user, None, &p, None).is_ok() {
                    break;
                }
            }
        }
    }
    if !sess.authenticated() {
        if let Some(pw) = &t.password {
            sess.userauth_password(&t.user, pw).map_err(|_| anyhow!("The server refused the password for {}", t.user))?;
        }
    }
    if !sess.authenticated() {
        bail!(
            "Could not sign in to {} as {}: no SSH key was accepted. Add the password in the download's link window, \
             or load your key in Pageant",
            t.host,
            t.user
        );
    }
    Ok(())
}

/// Runs on its own thread: connect, sign in, then send the file from `from` on.
fn read_remote(t: Target, from: u64, haul_hosts: PathBuf, tx: mpsc::Sender<Msg>) {
    let res = (|| -> Result<()> {
        let addr = (t.host.as_str(), t.port)
            .to_socket_addrs()
            .with_context(|| format!("Could not find {}", t.host))?
            .next()
            .ok_or_else(|| anyhow!("Could not find {}", t.host))?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(20)).with_context(|| format!("Could not reach {}", t.host))?;
        let mut sess = Session::new()?;
        sess.set_tcp_stream(tcp);
        sess.set_timeout(30_000);
        sess.handshake().with_context(|| format!("{} did not start an SSH session", t.host))?;
        check_host(&sess, &t, &haul_hosts)?;
        sign_in(&sess, &t)?;
        let sftp = sess.sftp().context("The server has no SFTP")?;
        let path = Path::new(&t.path);
        let size = sftp.stat(path).map_err(|e| anyhow!("{}: {}", t.path, e.message()))?.size;
        if tx.blocking_send(Msg::Size(size)).is_err() {
            return Ok(());
        }
        let mut f = sftp.open(path).map_err(|e| anyhow!("Could not open {}: {}", t.path, e.message()))?;
        if from > 0 {
            f.seek(SeekFrom::Start(from))?;
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = f.read(&mut buf).context("The connection to the server broke")?;
            if n == 0 {
                return Ok(());
            }
            if tx.blocking_send(Msg::Data(buf[..n].to_vec())).is_err() {
                return Ok(()); // paused or removed
            }
        }
    })();
    if let Err(e) = res {
        let _ = tx.blocking_send(Msg::Fail(e));
    }
}

pub async fn run(eng: &Arc<Engine>, d: &Download, job: &Arc<Job>) -> Result<()> {
    let id = d.id;
    let headers: HashMap<String, String> = serde_json::from_str(&d.headers).unwrap_or_default();
    let t = target(&d.url, &headers)?;
    let dir = PathBuf::from(&d.save_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("Could not create the folder {}", dir.display()))?;
    let name = d.file_name.clone();
    let part = dir.join(format!("{name}.part"));
    let mut done = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);

    eng.emit_progress(&ProgressEvent { id, downloaded: done as i64, size: d.size, speed: 0.0, eta: None, pieces: vec![], phase: "Connecting".into() });
    let (tx, mut rx) = mpsc::channel::<Msg>(8);
    let hosts = eng.data_dir.join("known_hosts");
    let from = done;
    std::thread::spawn(move || read_remote(t, from, hosts, tx));

    let mut size: Option<i64> = d.size;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&part).with_context(|| format!("Could not write {}", part.display()))?;
    let (mut last_t, mut last_done, mut speed, mut since_save) = (Instant::now(), done, 0.0f64, 0u32);
    loop {
        let msg = tokio::select! {
            m = rx.recv() => m,
            _ = job.cancel.cancelled() => {
                drop(rx); // the reading thread stops at its next send
                eng.db.set_progress(id, done as i64, size)?;
                return Ok(());
            }
        };
        match msg {
            None => break,
            Some(Msg::Fail(e)) => {
                eng.db.set_progress(id, done as i64, size)?;
                return Err(e);
            }
            Some(Msg::Size(s)) => {
                size = s.map(|s| s as i64);
                if let Some(s) = s {
                    if done > s {
                        bail!("The unfinished file is bigger than the file on the server. Remove it and start again");
                    }
                }
                eng.db.set_progress(id, done as i64, size)?;
            }
            Some(Msg::Data(b)) => {
                job.limit.acquire(b.len()).await;
                file.write_all(&b).context("Could not write to the disk")?;
                done += b.len() as u64;
            }
        }
        let dt = last_t.elapsed().as_secs_f64();
        if dt >= 0.5 {
            let inst = (done - last_done) as f64 / dt;
            speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
            (last_t, last_done) = (Instant::now(), done);
            let eta = size.filter(|_| speed > 1.0).map(|s| (s - done as i64).max(0) as f64 / speed);
            let fill = size.map(|s| (done as f32 / s.max(1) as f32).clamp(0.0, 1.0)).unwrap_or(0.0);
            eng.emit_progress(&ProgressEvent {
                id, downloaded: done as i64, size, speed, eta,
                pieces: vec![Piece { w: 1.0, fill, active: true, got: done as i64 }], phase: "Receiving data over SFTP".into(),
            });
            since_save += 1;
            if since_save >= 4 {
                since_save = 0;
                eng.db.set_progress(id, done as i64, size)?;
            }
        }
    }
    file.flush()?;
    drop(file);
    if let Some(s) = size {
        if done as i64 != s {
            eng.db.set_progress(id, done as i64, size)?;
            bail!("The connection ended after {done} of {s} bytes");
        }
    }

    let final_size = done as i64;
    let target_name = util::free_final_name(&dir, &name);
    let target = dir.join(&target_name);
    std::fs::rename(&part, &target).with_context(|| format!("Could not rename to {}", target.display()))?;
    if target_name != name {
        eng.db.set_file_name(id, &target_name)?;
    }
    eng.db.set_progress(id, final_size, Some(final_size))?;
    // the password is not kept once the file is in
    if headers.contains_key(":password") {
        let mut h = headers.clone();
        h.remove(":password");
        eng.db.set_headers(id, &serde_json::to_string(&h)?)?;
    }
    eng.emit_progress(&ProgressEvent {
        id, downloaded: final_size, size: Some(final_size), speed: 0.0, eta: Some(0.0),
        pieces: vec![Piece { w: 1.0, fill: 1.0, active: false, got: final_size }], phase: "Finished".into(),
    });
    let mut d2 = eng.db.get(id)?;
    d2.file_name = target_name;
    eng.finish(&d2, &target, None).await
}
