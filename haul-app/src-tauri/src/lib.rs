mod bridge;
mod checksum;
mod db;
mod engine;
mod resolver;
mod selftest;
#[cfg(feature = "torrent")]
mod torrent;
mod util;
mod video;

use engine::{AddRequest, AddResult, Engine};
use std::{collections::HashMap, path::PathBuf, sync::{Arc, Mutex}};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, State, WindowEvent,
};
use tauri_plugin_opener::OpenerExt;

/// Links the browser sent while the window was still loading.
pub struct Pending(pub Mutex<HashMap<u64, bridge::BrowserAdd>>);
static NEXT_WINDOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// IDM-style: every link from the browser gets its own small "Download File Info" window,
/// apart from the main window. After Start it turns into that download's progress window.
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
            .center()
            .focused(true)
            .build();
        if let Ok(w) = built {
            let _ = w.set_focus();
        }
    });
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
    s.entry("root_dir".into()).or_insert_with(|| util::default_root().to_string_lossy().into_owned());
    s.entry("connections".into()).or_insert_with(|| "8".into());
    s.entry("max_active".into()).or_insert_with(|| "3".into());
    s.entry("auto_checksum".into()).or_insert_with(|| "1".into());
    s.entry("bridge_port".into()).or_insert_with(|| bridge::DEFAULT_PORT.to_string());
    s.entry("ride".into()).or_insert_with(|| "boat".into());
    s.entry("trail".into()).or_insert_with(|| "scene".into());
    s.entry("close_to_tray".into()).or_insert_with(|| "1".into());
    s.insert("data_dir".into(), eng.data_dir.to_string_lossy().into_owned());
    Ok(s)
}

#[tauri::command]
fn set_setting(eng: Eng, key: String, value: String) -> Res<()> {
    let allowed = ["root_dir", "connections", "max_active", "auto_checksum", "ride", "trail", "close_to_tray", "theme", "browser_auto_start"];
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
    if p.exists() {
        app.opener().reveal_item_in_dir(p).map_err(e)
    } else {
        let d = eng.db.get(id).map_err(ea)?;
        app.opener().open_path(d.save_dir, None::<&str>).map_err(e)
    }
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
fn open_main(app: AppHandle) {
    show_main(&app);
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Pending(Mutex::new(HashMap::new())))
        .setup(|app| {
            let data_dir = match std::env::var_os("HAUL_DATA_DIR") {
                Some(d) => PathBuf::from(d),
                None => app.path().app_data_dir()?,
            };
            let eng = Engine::new(app.handle().clone(), data_dir)?;
            app.manage(eng.clone());
            tauri::async_runtime::spawn(bridge::serve(eng.clone()));
            eng.kick();
            if let Ok(urls) = std::env::var("HAUL_SELFTEST") {
                tauri::async_runtime::spawn(selftest::run(eng.clone(), urls));
            }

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
            Ok(())
        })
        .on_window_event(|w, ev| {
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
        })
        .invoke_handler(tauri::generate_handler![
            list, resolve, add, pause, resume, start_now, remove, set_speed_limit, set_after, settings, set_setting,
            new_pairing_token, open_file, open_folder, video_probe, tools, install_tool, verify, take_pending, peek, open_main, quit
        ])
        .run(tauri::generate_context!())
        .expect("error while running Haul");
}
