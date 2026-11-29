// Pas de console noire sous Windows en release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use vibelauncher_core::events::{Events, LaunchInfo};
use vibelauncher_core::rpc::Rpc;
use vibelauncher_core::reqwest::Client;
use vibelauncher_core::{auth, fsutil, http, launch, media, paths, store};

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Stores exposés à l'interface (le fichier du compte Microsoft n'en fait volontairement pas partie).
const STORES: &[&str] = &[
    "settings", "servers", "stats", "theme", "wallpaper", "lang", "challenges", "minegame", "mods-state", "profiles",
];

struct AppState {
    client: Client,
    account: Mutex<Option<auth::Account>>,
    scanned: Mutex<HashSet<PathBuf>>,
    launching: Arc<AtomicBool>,
    rpc: Arc<Rpc>,
}

struct TauriEvents {
    app: AppHandle,
    rpc: Arc<Rpc>,
}

impl Events for TauriEvents {
    fn log(&self, msg: &str) {
        let _ = self.app.emit("launch-log", msg);
    }
    fn progress(&self, task: u32, total: u32, label: &str) {
        let _ = self.app.emit("launch-progress", json!({ "task": task, "total": total, "type": label }));
        // Rich Presence : seulement pendant le téléchargement du jeu
        if label.starts_with("Assets") {
            self.rpc.progress(task, "assets");
        } else if label.starts_with("Biblio") {
            self.rpc.progress(task, "classes");
        }
    }
    fn started(&self) {
        let _ = self.app.emit("launch-started", ());
    }
    fn closed(&self, code: i32) {
        self.rpc.menu();
        let _ = self.app.emit("launch-close", code);
    }
    fn error(&self, msg: &str) {
        self.rpc.menu();
        let _ = self.app.emit("launch-error", msg);
    }
    fn launching(&self, info: &LaunchInfo) {
        self.rpc.launching(info);
    }
    fn playing(&self, info: &LaunchInfo) {
        self.rpc.playing(info);
    }
}

fn check_store(name: &str) -> CmdResult<()> {
    if STORES.contains(&name) { Ok(()) } else { Err(format!("Store inconnu : {name}")) }
}

// ------------------------------------------------------------ fenêtre

#[tauri::command]
fn window_minimize(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.minimize();
    }
}

#[tauri::command]
fn window_maximize(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_maximized().unwrap_or(false) { let _ = w.unmaximize(); } else { let _ = w.maximize(); }
    }
}

#[tauri::command]
fn window_close(app: AppHandle) {
    app.exit(0);
}

// ------------------------------------------------------ réglages / stores

#[tauri::command]
fn get_minecraft_dir() -> String {
    paths::default_minecraft_dir().to_string_lossy().into_owned()
}

#[tauri::command]
async fn browse_directory(app: AppHandle) -> CmdResult<Option<String>> {
    tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(err)
}

#[tauri::command]
fn store_load(name: String) -> CmdResult<Option<Value>> {
    check_store(&name)?;
    store::read(&name).map_err(err)
}

#[tauri::command]
fn store_save(name: String, value: Value) -> CmdResult<()> {
    check_store(&name)?;
    store::write(&name, &value).map_err(err)
}

// ------------------------------------------------- mondes, packs, logs

#[tauri::command]
fn list_worlds(game_dir: String) -> Vec<fsutil::World> {
    fsutil::list_worlds(Path::new(&game_dir))
}

#[tauri::command]
async fn backup_single_world(game_dir: String, world_name: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || fsutil::backup_world(Path::new(&game_dir), &world_name).is_ok())
        .await
        .unwrap_or(false)
}

#[tauri::command]
async fn backup_world(app: AppHandle, game_dir: String) -> bool {
    let ok = tauri::async_runtime::spawn_blocking(move || fsutil::backup_all_worlds(Path::new(&game_dir)).is_ok())
        .await
        .unwrap_or(false);
    if ok {
        let _ = app.emit("notify", "Backup complet effectué !");
    }
    ok
}

#[tauri::command]
fn list_resourcepacks(game_dir: String) -> Vec<fsutil::ResourcePack> {
    fsutil::list_resourcepacks(Path::new(&game_dir))
}

#[tauri::command]
fn delete_resourcepack(game_dir: String, name: String) -> bool {
    fsutil::delete_resourcepack(Path::new(&game_dir), &name).is_ok()
}

#[tauri::command]
fn delete_world(game_dir: String, world_name: String) -> bool {
    fsutil::delete_world(Path::new(&game_dir), &world_name).is_ok()
}

#[tauri::command]
fn read_log(game_dir: String) -> Option<String> {
    fsutil::read_log(Path::new(&game_dir))
}

#[tauri::command]
fn list_crashes(game_dir: String) -> Vec<fsutil::Crash> {
    fsutil::list_crashes(Path::new(&game_dir))
}

// ------------------------------------------------------------ nettoyeur

#[tauri::command]
fn cleaner_scan(state: State<'_, AppState>, targets: Vec<fsutil::CleanTarget>) -> BTreeMap<String, fsutil::CleanResult> {
    let res = fsutil::cleaner_scan(&targets);
    // On ne pourra supprimer QUE ce que ce scan a trouvé.
    let mut set = state.scanned.lock().unwrap();
    set.clear();
    set.extend(res.values().flat_map(|r| r.files.iter().map(PathBuf::from)));
    res
}

#[tauri::command]
fn cleaner_delete(state: State<'_, AppState>, files: Vec<String>) -> Value {
    let allowed = state.scanned.lock().unwrap();
    let (mut deleted, mut freed) = (0u32, 0u64);
    for f in files {
        let p = PathBuf::from(&f);
        if !allowed.contains(&p) {
            continue;
        }
        if let Ok(md) = std::fs::metadata(&p) {
            if std::fs::remove_file(&p).is_ok() {
                deleted += 1;
                freed += md.len();
            }
        }
    }
    json!({ "deleted": deleted, "freed": freed })
}

// ------------------------------------------------------ ouvrir / skins

#[tauri::command]
fn open_path(app: AppHandle, path: String) {
    let _ = app.opener().open_path(path, None::<&str>);
}

#[tauri::command]
fn open_url(app: AppHandle, url: String) {
    if url.starts_with("https://") || url.starts_with("http://") {
        let _ = app.opener().open_url(url, None::<&str>);
    }
}

#[tauri::command]
async fn download_skin(app: AppHandle, state: State<'_, AppState>, url: String) -> CmdResult<()> {
    if !url.starts_with("https://") {
        return Err("URL de skin invalide".into());
    }
    let dest = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Enregistrer le skin")
            .set_file_name("skin.png")
            .add_filter("PNG", &["png"])
            .blocking_save_file()
            .and_then(|p| p.into_path().ok())
    })
    .await
    .map_err(err)?;
    let Some(dest) = dest else { return Ok(()) };
    let bytes = state.client.get(&url).send().await.map_err(err)?.error_for_status().map_err(err)?.bytes().await.map_err(err)?;
    std::fs::write(dest, bytes).map_err(err)
}

// ------------------------------------------- réseau, captures, Chess.com

#[tauri::command]
async fn ping_server(host: String, port: Option<u16>) -> Option<u64> {
    fsutil::ping(&host, port.unwrap_or(25565)).await
}

#[tauri::command]
fn list_screenshots(dir: String) -> Vec<String> {
    fsutil::list_screenshots(Path::new(&dir))
}

#[tauri::command]
fn ensure_dir(dir: String) -> bool {
    fsutil::ensure_dir(Path::new(&dir))
}

/// Morceau de musique (téléchargé côté Rust, mis en cache, renvoyé en octets bruts).
#[tauri::command]
async fn fetch_audio(state: State<'_, AppState>, url: String) -> CmdResult<tauri::ipc::Response> {
    let bytes = media::fetch_cached(&state.client, &url).await.map_err(err)?;
    Ok(tauri::ipc::Response::new(bytes))
}

const CHESS_URL: &str = "https://www.chess.com/daily-chess-puzzle";

fn show_chess(app: &AppHandle, width: f64, height: f64, title: &str) -> tauri::Result<()> {
    if let Some(w) = app.get_webview_window("chess") {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let url: tauri::Url = CHESS_URL.parse().expect("url chess");
    let mut b = WebviewWindowBuilder::new(app, "chess", WebviewUrl::External(url))
        .title(title)
        .inner_size(width, height)
        .min_inner_size(640.0, 520.0)
        .center();
    if let Some(main) = app.get_webview_window("main") {
        b = b.parent(&main)?;
    }
    b.build()?;
    Ok(())
}

/// Puzzle du jour Chess.com dans une vraie fenêtre.
#[tauri::command]
fn open_chess_window(app: AppHandle) {
    if show_chess(&app, 960.0, 820.0, "Chess.com — Puzzle du jour").is_err() {
        let _ = app.opener().open_url(CHESS_URL, None::<&str>);
    }
}

/// Variante « modale » : la fenêtre principale se cache, et revient à la fermeture de Chess.com.
#[tauri::command]
fn chess_modal_show(app: AppHandle) {
    if show_chess(&app, 1100.0, 820.0, "Chess.com — Daily Puzzle").is_err() {
        let _ = app.opener().open_url(CHESS_URL, None::<&str>);
        return;
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.hide();
    }
    if let Some(chess) = app.get_webview_window("chess") {
        let handle = app.clone();
        chess.on_window_event(move |ev| {
            if let tauri::WindowEvent::Destroyed = ev {
                if let Some(m) = handle.get_webview_window("main") {
                    let _ = m.show();
                }
            }
        });
    }
}

#[tauri::command]
fn chess_modal_hide(app: AppHandle) {
    if let Some(c) = app.get_webview_window("chess") {
        let _ = c.close();
    }
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.show();
    }
}

// --------------------------------------------------------- compte Microsoft

async fn do_ms_login(app: &AppHandle, client: &Client) -> CmdResult<auth::Account> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let tx = Arc::new(Mutex::new(Some(tx)));

    let nav_tx = tx.clone();
    let url: tauri::Url = auth::auth_url().parse().map_err(err)?;
    let mut builder = WebviewWindowBuilder::new(app, "ms-auth", WebviewUrl::External(url))
        .title("Connexion Microsoft — VibeLauncher")
        .inner_size(520.0, 680.0)
        .center()
        .on_navigation(move |u| {
            if let Some(res) = auth::parse_redirect(u.as_str()) {
                if let Some(t) = nav_tx.lock().unwrap().take() {
                    let _ = t.send(res);
                }
                return false; // on garde le code, on ne charge pas la page de redirection
            }
            true
        });
    if let Some(main) = app.get_webview_window("main") {
        builder = builder.parent(&main).map_err(err)?;
    }
    let win = builder.build().map_err(err)?;

    let close_tx = tx.clone();
    win.on_window_event(move |ev| {
        if let tauri::WindowEvent::Destroyed = ev {
            if let Some(t) = close_tx.lock().unwrap().take() {
                let _ = t.send(Err("Fenêtre fermée".into()));
            }
        }
    });

    let waited = tokio::time::timeout(Duration::from_secs(180), rx).await;
    let _ = win.close();
    let code = match waited {
        Err(_) => return Err("Timeout".into()),
        Ok(Err(_)) => return Err("Connexion annulée".into()),
        Ok(Ok(r)) => r?,
    };
    auth::login_with_code(client, &code).await.map_err(err)
}

#[tauri::command]
async fn ms_login(app: AppHandle, state: State<'_, AppState>) -> CmdResult<Value> {
    Ok(match do_ms_login(&app, &state.client).await {
        Ok(acc) => {
            let name = acc.name.clone();
            let _ = auth::save(&acc);
            *state.account.lock().unwrap() = Some(acc);
            json!({ "success": true, "name": name })
        }
        Err(e) => json!({ "success": false, "error": e }),
    })
}

#[tauri::command]
fn ms_logout(state: State<'_, AppState>) -> bool {
    *state.account.lock().unwrap() = None;
    auth::delete_saved();
    true
}

#[tauri::command]
fn ms_get_account(state: State<'_, AppState>) -> Option<Value> {
    let mut guard = state.account.lock().unwrap();
    if guard.is_none() {
        *guard = auth::load_saved();
    }
    guard.as_ref().map(|a| a.public_json())
}

// ------------------------------------------------------------- lancement

fn mods_root(app: &AppHandle) -> PathBuf {
    let mut cands: Vec<PathBuf> = vec![];
    if let Ok(r) = app.path().resource_dir() {
        cands.push(r.join("mods"));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        cands.push(d.join("mods"));
    }
    cands.push(PathBuf::from("mods"));
    cands.push(PathBuf::from("../mods"));
    cands.into_iter().find(|p| p.is_dir()).unwrap_or_else(|| PathBuf::from("mods"))
}

#[tauri::command]
fn launch_minecraft(app: AppHandle, state: State<'_, AppState>, req: launch::LaunchRequest) -> CmdResult<()> {
    if state.launching.swap(true, Ordering::SeqCst) {
        return Err("Un lancement est déjà en cours".into());
    }
    let ctx = Arc::new(launch::Ctx {
        mods_root: mods_root(&app),
        client: state.client.clone(),
        events: Arc::new(TauriEvents { app: app.clone(), rpc: state.rpc.clone() }),
    });
    let flag = state.launching.clone();
    tauri::async_runtime::spawn(async move {
        launch::run(req, ctx).await;
        flag.store(false, Ordering::SeqCst);
    });
    Ok(())
}

// ------------------------------------------------------------------ main

/// Données lues de façon *synchrone* par `ipc-shim.js` au chargement de la page
/// (remplace les `ipcRenderer.sendSync('load-…')` d'Electron).
fn preload_script() -> String {
    let mut stores = serde_json::Map::new();
    for name in STORES {
        if let Ok(Some(v)) = store::read(name) {
            stores.insert((*name).into(), v);
        }
    }
    let account = auth::load_saved().map(|a| a.public_json());
    let payload = json!({
        "stores": stores,
        "account": account,
        "minecraftDir": paths::default_minecraft_dir(),
        "homeDir": std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| h.to_string_lossy().into_owned()),
    });
    format!("window.__VIBE_PRELOAD = {};", payload)
}

fn main() {
    let rpc = Arc::new(Rpc::start());
    let rpc_exit = rpc.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            client: http::client(),
            account: Mutex::new(None),
            scanned: Mutex::new(HashSet::new()),
            launching: Arc::new(AtomicBool::new(false)),
            rpc,
        })
        .setup(|app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("VibeLauncher")
                .inner_size(1100.0, 700.0)
                .min_inner_size(900.0, 600.0)
                .decorations(false)
                .initialization_script(preload_script())
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            window_minimize,
            window_maximize,
            window_close,
            get_minecraft_dir,
            browse_directory,
            store_load,
            store_save,
            list_worlds,
            backup_single_world,
            backup_world,
            list_resourcepacks,
            delete_resourcepack,
            delete_world,
            read_log,
            list_crashes,
            cleaner_scan,
            cleaner_delete,
            open_path,
            open_url,
            download_skin,
            ping_server,
            fetch_audio,
            list_screenshots,
            ensure_dir,
            open_chess_window,
            chess_modal_show,
            chess_modal_hide,
            ms_login,
            ms_logout,
            ms_get_account,
            launch_minecraft,
        ])
        .build(tauri::generate_context!())
        .expect("erreur au lancement de VibeLauncher")
        .run(move |_app, event| {
            if let tauri::RunEvent::Exit = event {
                rpc_exit.shutdown(); // efface le statut Discord
            }
        });
}
