mod assoc;
mod bridge;
mod checksum;
mod db;
mod engine;
mod license;
mod mp4mux;
mod resolver;
#[cfg(desktop)]
mod selftest;
#[cfg(desktop)]
mod sftp;
mod stream;
#[cfg(feature = "torrent")]
mod torrent;
mod util;
mod video;
mod youtube;

use engine::{AddRequest, AddResult, Engine};
use std::{collections::HashMap, path::PathBuf, sync::{Arc, Mutex}};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(desktop)]
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    WindowEvent,
};
use tauri_plugin_opener::OpenerExt;

/// Links the browser sent while the window was still loading.
pub struct Pending(pub Mutex<HashMap<u64, bridge::BrowserAdd>>);
#[cfg(desktop)]
static NEXT_WINDOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// IDM-style: every link from the browser gets its own small "Download File Info" window,
/// apart from the main window. After Start it turns into that download's progress window.
#[cfg(desktop)]
pub fn open_save_window(app: &AppHandle, add: bridge::BrowserAdd) {
    let n = NEXT_WINDOW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(p) = app.try_state::<Pending>() {
        p.0.lock().unwrap().insert(n, add);
    }
    let app = app.clone();
    // windows must be made off the thread that handles the request
    tauri::async_runtime::spawn(async move {
        let built = tauri::WebviewWindowBuilder::new(&app, format!("save-{n}"), tauri::WebviewUrl::App(format!("save.html?n={n}").into()))
            .title("Download File Info")
            .inner_size(600.0, 336.0)
            .resizable(false)
            .maximizable(false)
            .minimizable(true)
            .always_on_top(true)
            // the same see-through glass as the main window
            .transparent(true)
            .effects(tauri::utils::config::WindowEffectsConfig {
                effects: vec![tauri::window::Effect::Acrylic],
                ..Default::default()
            })
            .center()
            .focused(true)
            .build();
        if let Ok(w) = built {
            let _ = w.set_focus();
        }
    });
}

#[cfg(mobile)]
pub fn open_save_window(app: &AppHandle, add: bridge::BrowserAdd) {
    queue_launch(app, vec![serde_json::json!({ "url": add.url })]);
}

/// .torrent files and magnet links Haul was opened with (Explorer, a browser), until the main
/// window picks them up: at start the window may not be listening yet.
pub struct Launch(pub Mutex<Vec<serde_json::Value>>);

#[cfg(desktop)]
fn launch_items(args: &[String], cwd: &str) -> Vec<serde_json::Value> {
    args.iter()
        .skip(1)
        .filter_map(|a| {
            let a = a.trim().trim_matches('"');
            if a.to_ascii_lowercase().starts_with("magnet:") {
                return Some(serde_json::json!({ "url": a }));
            }
            if !a.to_ascii_lowercase().ends_with(".torrent") {
                return None;
            }
            let p = PathBuf::from(a);
            let p = if p.is_absolute() { p } else { PathBuf::from(cwd).join(p) };
            p.is_file().then(|| serde_json::json!({ "torrent": p.to_string_lossy() }))
        })
        .collect()
}

fn queue_launch(app: &AppHandle, items: Vec<serde_json::Value>) {
    if items.is_empty() {
        return;
    }
    if let Some(l) = app.try_state::<Launch>() {
        l.0.lock().unwrap().extend(items);
    }
    show_main(app);
    let _ = app.emit_to("main", "haul-launch", ());
}

/// Extract the first downloadable URL (http/https/magnet) from shared text (e.g. Android Share Sheet).
pub fn extract_shared_url(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    for token in trimmed.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | ',' | ';'));
        let lower = cleaned.to_ascii_lowercase();
        if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("magnet:") {
            return Some(cleaned.to_string());
        }
    }
    None
}

#[tauri::command]
fn receive_share(app: AppHandle, text: String) -> Option<String> {
    let url = extract_shared_url(&text)?;
    queue_launch(&app, vec![serde_json::json!({ "url": url })]);
    Some(url)
}

#[cfg(not(desktop))]
#[tauri::command]
fn selftest_note(_v: String) {}

#[cfg(desktop)]
use selftest::selftest_note;

#[tauri::command]
fn take_launch(l: State<Launch>) -> Vec<serde_json::Value> {
    std::mem::take(&mut *l.0.lock().unwrap())
}

fn this_exe() -> Res<PathBuf> {
    std::env::current_exe().map_err(e)
}

#[tauri::command]
fn assoc_status() -> Res<assoc::Status> {
    Ok(assoc::status(&assoc::Paths::user(), &this_exe()?))
}

/// The "Open .torrent files and magnet links with Haul" switch.
#[tauri::command]
async fn set_assoc(eng: Eng<'_>, on: bool) -> Res<assoc::Status> {
    eng.db.set_setting("torrent_assoc", if on { "1" } else { "0" }).map_err(ea)?;
    let exe = this_exe()?;
    tauri::async_runtime::spawn_blocking(move || {
        let p = assoc::Paths::user();
        if on {
            assoc::register(&p, &exe)
        } else {
            assoc::unregister(&p, &exe).map(|_| assoc::status(&p, &exe))
        }
    })
    .await
    .map_err(e)?
    .map_err(ea)
}

/// Windows' Default apps page, where the user can pick Haul for .torrent and magnet.
#[tauri::command]
fn open_default_apps(app: AppHandle) -> Res<()> {
    #[cfg(windows)]
    {
        app.opener().open_url("ms-settings:defaultapps", None::<&str>).map_err(e)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("Default apps settings are available on Windows only".into())
    }
}

/// Opens a contact link from the pricing page. Web, mail and phone links only,
/// so the page can never be used to launch a local program.
#[tauri::command]
fn open_link(app: AppHandle, url: String) -> Res<()> {
    if !["https://", "mailto:", "tel:"].iter().any(|p| url.starts_with(p)) {
        return Err("This link can't be opened".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(e)
}

type Eng<'a> = State<'a, Arc<Engine>>;
type Res<T> = Result<T, String>;

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("{err:#}")
}
fn ea(err: anyhow::Error) -> String {
    format!("{err:#}")
}

#[tauri::command]
fn list(eng: Eng) -> Res<Vec<db::Download>> {
    eng.db.list().map_err(ea)
}

#[tauri::command]
async fn resolve(eng: Eng<'_>, input: String) -> Res<resolver::Resolved> {
    let _ = &eng;
    let c = engine::make_client(&HashMap::new()).map_err(ea)?;
    resolver::resolve(&c, &input).await.map_err(ea)
}

/// A .torrent file on the user's computer: read it and keep Haul's own copy, for the save window.
#[tauri::command]
fn open_torrent_file(eng: Eng, path: String) -> Res<serde_json::Value> {
    #[cfg(feature = "torrent")]
    {
        let m = torrent::import_local(&eng, &path).map_err(ea)?;
        Ok(serde_json::json!({ "meta": m, "key": torrent::FILE_KEY }))
    }
    #[cfg(not(feature = "torrent"))]
    {
        let _ = (eng, path);
        Err("This build has no torrent support".into())
    }
}

/// What is inside a torrent (magnet, web .torrent, or Haul's copy), for picking files.
#[tauri::command]
async fn torrent_files(eng: Eng<'_>, url: String, headers: HashMap<String, String>) -> Res<serde_json::Value> {
    #[cfg(feature = "torrent")]
    {
        let eng = eng.inner().clone();
        let m = torrent::inspect(&eng, &url, &headers).await.map_err(ea)?;
        Ok(serde_json::json!({ "meta": m, "key": torrent::FILE_KEY, "only_key": torrent::ONLY_FILES_KEY }))
    }
    #[cfg(not(feature = "torrent"))]
    {
        let _ = (eng, url, headers);
        Err("This build has no torrent support".into())
    }
}

#[tauri::command]
fn add(eng: Eng, req: AddRequest) -> Res<AddResult> {
    eng.add(req).map_err(ea)
}

#[tauri::command]
fn pause(eng: Eng, id: i64) -> Res<()> {
    eng.pause(id).map_err(ea)
}

#[tauri::command]
fn resume(eng: Eng, id: i64) -> Res<()> {
    eng.resume(id).map_err(ea)
}

#[tauri::command]
fn start_now(eng: Eng, id: i64) -> Res<()> {
    eng.start_now(id).map_err(ea)
}

#[tauri::command]
async fn remove(eng: Eng<'_>, id: i64, delete_files: bool) -> Res<()> {
    let eng = eng.inner().clone();
    eng.remove(id, delete_files).await.map_err(ea)
}

#[tauri::command]
fn set_speed_limit(eng: Eng, id: i64, bps: i64) -> Res<()> {
    eng.set_speed_limit(id, bps).map_err(ea)
}

#[tauri::command]
fn set_after(eng: Eng, id: i64, after: serde_json::Value) -> Res<()> {
    eng.db.set_after(id, &after.to_string()).map_err(ea)
}

#[tauri::command]
fn settings(eng: Eng) -> Res<HashMap<String, String>> {
    let mut s = eng.db.settings().map_err(ea)?;
    s.entry("root_dir".into()).or_insert_with(|| eng.default_root_dir.to_string_lossy().into_owned());
    s.entry("connections".into()).or_insert_with(|| if cfg!(mobile) { "6" } else { "8" }.into());
    s.entry("max_active".into()).or_insert_with(|| "3".into());
    s.entry("auto_checksum".into()).or_insert_with(|| "1".into());
    s.entry("bridge_port".into()).or_insert_with(|| bridge::DEFAULT_PORT.to_string());
    s.entry("ride".into()).or_insert_with(|| "boat".into());
    s.entry("trail".into()).or_insert_with(|| "scene".into());
    s.entry("close_to_tray".into()).or_insert_with(|| "1".into());
    s.entry("http3".into()).or_insert_with(|| "1".into());
    s.entry("torrent_assoc".into()).or_insert_with(|| "1".into());
    s.entry("seed".into()).or_insert_with(|| "0".into());
    s.entry("seed_ratio".into()).or_insert_with(|| "1".into());
    s.entry("seed_hours".into()).or_insert_with(|| "24".into());
    s.insert("data_dir".into(), eng.data_dir.to_string_lossy().into_owned());
    s.insert("mobile".into(), if cfg!(mobile) { "1" } else { "0" }.into());
    Ok(s)
}

#[tauri::command]
fn set_setting(eng: Eng, key: String, value: String) -> Res<()> {
    let allowed = [
        "root_dir", "connections", "max_active", "auto_checksum", "ride", "trail", "close_to_tray", "theme", "browser_auto_start",
        "http3", "seed", "seed_ratio", "seed_hours",
    ];
    // dir_<Category>: "Remember this path for this category" in the download window
    let remembered_dir = key.starts_with("dir_") && key.len() < 40 && key[4..].chars().all(|c| c.is_ascii_alphanumeric());
    if !allowed.contains(&key.as_str()) && !remembered_dir {
        return Err(format!("Unknown setting {key}"));
    }
    eng.db.set_setting(&key, &value).map_err(ea)?;
    if key == "max_active" {
        eng.kick();
    }
    Ok(())
}

#[tauri::command]
fn new_pairing_token(eng: Eng) -> Res<String> {
    let t = bridge::new_token();
    eng.db.set_setting("token", &t).map_err(ea)?;
    Ok(t)
}

fn path_of(eng: &Engine, id: i64) -> Res<PathBuf> {
    let d = eng.db.get(id).map_err(ea)?;
    Ok(PathBuf::from(&d.save_dir).join(&d.file_name))
}

#[tauri::command]
fn open_file(app: AppHandle, eng: Eng, id: i64) -> Res<()> {
    let mut p = path_of(&eng, id)?;
    if !p.exists() {
        // a torrent with many files: open its folder instead
        p = PathBuf::from(eng.db.get(id).map_err(ea)?.save_dir);
    }
    app.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(e)
}

#[tauri::command]
fn open_folder(app: AppHandle, eng: Eng, id: i64) -> Res<()> {
    let p = path_of(&eng, id)?;
    #[cfg(desktop)]
    if p.exists() {
        return app.opener().reveal_item_in_dir(p).map_err(e);
    }
    let d = eng.db.get(id).map_err(ea)?;
    app.opener().open_path(d.save_dir, None::<&str>).map_err(e)
}

#[tauri::command]
async fn video_probe(eng: Eng<'_>, url: String) -> Res<video::VideoInfo> {
    let eng = eng.inner().clone();
    video::probe(&eng, &url, None).await.map_err(ea)
}

#[tauri::command]
fn tools(eng: Eng) -> video::Tools {
    video::tools(&eng)
}

#[tauri::command]
async fn install_tool(eng: Eng<'_>, tool: String) -> Res<()> {
    let eng = eng.inner().clone();
    video::install(&eng, &tool).await.map_err(ea)
}

#[tauri::command]
async fn verify(eng: Eng<'_>, id: i64, expected: String) -> Res<String> {
    let eng = eng.inner().clone();
    let (algo, hash) = checksum::parse_expected(&expected).ok_or("That doesn't look like a checksum")?;
    let p = path_of(&eng, id)?;
    eng.db.set_checksum(id, Some(&algo), Some(&hash), Some("checking")).map_err(ea)?;
    eng.changed();
    let got = checksum::file_hash(&p, &algo).await.map_err(ea)?;
    let state = if got.eq_ignore_ascii_case(&hash) { "ok" } else { "mismatch" };
    eng.db.set_checksum(id, None, None, Some(state)).map_err(ea)?;
    eng.changed();
    Ok(state.into())
}

#[tauri::command]
fn take_pending(p: State<Pending>, n: u64) -> Option<bridge::BrowserAdd> {
    p.0.lock().unwrap().remove(&n)
}

/// Size and server file name of a plain link, for the download window.
#[tauri::command]
async fn peek(url: String, headers: HashMap<String, String>) -> Res<serde_json::Value> {
    if !url.starts_with("http") {
        return Ok(serde_json::json!({}));
    }
    let c = engine::make_client(&headers).map_err(ea)?;
    let p = engine::peek(&c, &url, &engine::Ask::from_headers(&headers)).await.map_err(ea)?;
    Ok(serde_json::json!({"size": p.size, "name": p.file_name, "resumable": p.resumable}))
}

#[tauri::command]
fn license_status(eng: Eng) -> license::Status {
    eng.license.status()
}

#[tauri::command]
async fn activate(eng: Eng<'_>, key: String) -> Res<license::Status> {
    let eng = eng.inner().clone();
    license::activate(&eng, &key).await
}

#[tauri::command]
async fn request_key(eng: Eng<'_>, email: String, payment: String, trx_id: String, sender: String) -> Res<()> {
    let eng = eng.inner().clone();
    license::request_key(&eng, &email, &payment, &trx_id, &sender).await
}

#[tauri::command]
async fn deactivate(eng: Eng<'_>) -> Res<license::Status> {
    let eng = eng.inner().clone();
    license::deactivate(&eng).await
}

#[tauri::command]
fn open_main(app: AppHandle) {
    show_main(&app);
}

/// IDM-style: a download's progress window is its own window on the desktop, apart from the
/// main window (one per download; opening it again brings the open one to the front).
/// On mobile, opens the in-app progress sheet inside the main window instead.
#[tauri::command]
fn open_progress(app: AppHandle, id: i64) {
    #[cfg(mobile)]
    {
        let _ = app.emit_to("main", "haul-open-progress", id);
        return;
    }
    #[cfg(desktop)]
    {
        let label = format!("prog-{id}");
        if let Some(w) = app.get_webview_window(&label) {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
            return;
        }
        // windows must be made off the thread that handles the request
        tauri::async_runtime::spawn(async move {
            let built = tauri::WebviewWindowBuilder::new(&app, label, tauri::WebviewUrl::App(format!("index.html?prog={id}").into()))
                .title("Haul")
                .inner_size(620.0, 420.0)
                .resizable(false)
                .maximizable(false)
                .minimizable(true)
                .transparent(true)
                .effects(tauri::utils::config::WindowEffectsConfig {
                    effects: vec![tauri::window::Effect::Acrylic],
                    ..Default::default()
                })
                .center()
                .focused(true)
                .build();
            if let Ok(w) = built {
                let _ = w.set_focus();
            }
        });
    }
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

fn show_main(app: &AppHandle) {
    #[cfg(desktop)]
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    #[cfg(mobile)]
    {
        let _ = app;
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut b = tauri::Builder::default();
    // a self-test runs beside the Haul the user has open, with its own data folder
    #[cfg(desktop)]
    if std::env::var_os("HAUL_SELFTEST").is_none() {
        b = b.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            show_main(app);
            queue_launch(app, launch_items(&args, &cwd));
        }));
    }
    b = b
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Pending(Mutex::new(HashMap::new())))
        .manage(Launch(Mutex::new(Vec::new())))
        .setup(|app| {
            let data_dir = match std::env::var_os("HAUL_DATA_DIR") {
                Some(d) => PathBuf::from(d),
                None => app.path().app_data_dir()?,
            };
            let default_root = util::default_root_for(&data_dir, app.path().download_dir().ok());
            let eng = Engine::new(app.handle().clone(), data_dir, default_root)?;
            app.manage(eng.clone());
            #[cfg(desktop)]
            tauri::async_runtime::spawn(bridge::serve(eng.clone()));
            license::spawn(eng.clone());
            eng.kick();
            // opened from Explorer or a browser with a .torrent file or a magnet link
            #[cfg(desktop)]
            {
                let args: Vec<String> = std::env::args().collect();
                let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                app.state::<Launch>().0.lock().unwrap().extend(launch_items(&args, &cwd));
            }
            // keep Haul's file types pointing at this copy (it may have moved); never in a self-test
            #[cfg(windows)]
            if std::env::var_os("HAUL_SELFTEST").is_none() && eng.setting_i64("torrent_assoc", 1) != 0 {
                if let Ok(exe) = std::env::current_exe() {
                    tauri::async_runtime::spawn_blocking(move || {
                        let _ = assoc::register(&assoc::Paths::user(), &exe);
                    });
                }
            }
            #[cfg(desktop)]
            if let Ok(urls) = std::env::var("HAUL_SELFTEST") {
                tauri::async_runtime::spawn(selftest::run(eng.clone(), urls));
            }

            #[cfg(desktop)]
            {
                let show = MenuItem::with_id(app, "show", "Show Haul", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&show, &quit])?;
                let mut tray = TrayIconBuilder::new()
                    .tooltip("Haul")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, ev| match ev.id.as_ref() {
                        "show" => show_main(app),
                        "quit" => app.exit(0),
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, ev| {
                        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                            show_main(tray.app_handle());
                        }
                    });
                if let Some(icon) = app.default_window_icon() {
                    tray = tray.icon(icon.clone());
                }
                tray.build(app)?;
            }
            Ok(())
        });

    #[cfg(desktop)]
    {
        b = b.on_window_event(|w, ev| {
            if let (WindowEvent::CloseRequested { api, .. }, "main") = (ev, w.label()) {
                let keep = w
                    .app_handle()
                    .try_state::<Arc<Engine>>()
                    .map(|e| e.setting_i64("close_to_tray", 1) == 1)
                    .unwrap_or(false);
                if keep {
                    api.prevent_close();
                    let _ = w.hide();
                }
            }
        });
    }

    b.invoke_handler(tauri::generate_handler![
        list, resolve, add, pause, resume, start_now, remove, set_speed_limit, set_after, settings, set_setting,
        new_pairing_token, open_file, open_folder, video_probe, tools, install_tool, verify, take_pending, peek, open_main, open_progress, quit,
        open_torrent_file, torrent_files, take_launch, receive_share, assoc_status, set_assoc, open_default_apps, selftest_note, license_status, activate, deactivate, open_link, request_key
    ])
    .run(tauri::generate_context!())
    .expect("error while running Haul");
}

#[cfg(test)]
mod share_tests {
    use super::extract_shared_url;

    #[test]
    fn extracts_url_from_android_share_text() {
        assert_eq!(
            extract_shared_url("Watch this awesome video! https://youtu.be/dQw4w9WgXcQ?si=abc").as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?si=abc")
        );
        assert_eq!(
            extract_shared_url("magnet:?xt=urn:btih:ABCDEF123456").as_deref(),
            Some("magnet:?xt=urn:btih:ABCDEF123456")
        );
        assert_eq!(extract_shared_url("just plain text without a link"), None);
    }
}
