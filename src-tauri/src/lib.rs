//! DrakeStar: launcher de Minecraft. Esta capa solo conecta la interfaz con `drakestar-mc` (que no depende de Tauri).
//!
//! Eventos hacia la UI: `progress` (etapa y fraccion), `game-line` (salida del juego), `game-state`, `msa` (login Microsoft),
//! `report` (reporte de error enviado).

use drakestar_mc::accounts::{Account, AccountList, Accounts};
use drakestar_mc::instances::{Instance, Instances};
use drakestar_mc::launch::{self, GameHandle};
use drakestar_mc::msa::{self, DeviceCode, Poll};
use drakestar_mc::progress::CancelFlag;
use drakestar_mc::settings::Settings;
use drakestar_mc::{manifest, play, server, support, Dirs, ProgressSink};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

type Res<T> = Result<T, String>;

/// Ids de instancia: solo minusculas, numeros, `-` y `_` (igual que `Instance::validate`); evita salirse de `instances/`.
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 48 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
fn s<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

struct AppState {
    dirs: Dirs,
    cancel: Mutex<CancelFlag>,
    game: Mutex<Option<GameHandle>>,
    /// Servidor local gestionado (instancias `local`); se cierra con el juego.
    server: Mutex<Option<GameHandle>>,
    login_cancel: Mutex<Option<Arc<AtomicBool>>>,
    busy: AtomicBool,
    /// El jugador cerro el juego desde el launcher: no cuenta como fallo.
    closing: AtomicBool,
}

#[derive(Serialize, Clone)]
struct Progress {
    stage: String,
    text: String,
    fraction: f32,
}

struct Sink {
    app: AppHandle,
    dirs: Dirs,
    cancel: CancelFlag,
    cur: Mutex<(String, String)>,
}

impl ProgressSink for Sink {
    fn stage(&self, id: &str, text: &str) {
        *self.cur.lock().unwrap() = (id.into(), text.into());
        support::app_log(&self.dirs, "INFO", &format!("[{id}] {text}"));
        let _ = self.app.emit("progress", Progress { stage: id.into(), text: text.into(), fraction: 0.0 });
    }
    fn fraction(&self, f: f32) {
        let (st, tx) = self.cur.lock().unwrap().clone();
        let _ = self.app.emit("progress", Progress { stage: st, text: tx, fraction: f });
    }
    fn log(&self, line: &str) {
        support::app_log(&self.dirs, "INFO", line);
    }
    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

#[derive(Serialize)]
struct AppInfo {
    version: &'static str,
    data_dir: String,
    os: &'static str,
    arch: &'static str,
    min_mc: &'static str,
    max_mc: &'static str,
    client_id_temporary: bool,
}

#[tauri::command]
fn app_info(st: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        data_dir: st.dirs.root().to_string_lossy().to_string(),
        os: drakestar_mc::os_name(),
        arch: drakestar_mc::arch_name(),
        min_mc: manifest::MIN_SUPPORTED,
        max_mc: manifest::MAX_SUPPORTED,
        client_id_temporary: Settings::load(&st.dirs).client_id_is_temporary(),
    }
}

// ---------- ajustes ----------
#[tauri::command]
fn settings_get(st: State<'_, AppState>) -> Settings {
    Settings::load(&st.dirs)
}
#[tauri::command]
fn settings_set(st: State<'_, AppState>, settings: Settings) -> Res<Settings> {
    settings.save(&st.dirs).map_err(s)?;
    Ok(settings)
}

// ---------- cuentas ----------
#[tauri::command]
fn accounts_list(st: State<'_, AppState>) -> AccountList {
    Accounts::new(&st.dirs).list()
}
#[tauri::command]
fn account_add_offline(st: State<'_, AppState>, name: String) -> Res<Account> {
    Accounts::new(&st.dirs).add_offline(name.trim()).map_err(s)
}
#[tauri::command]
async fn account_add_elyby(st: State<'_, AppState>, username: String, password: String, totp: String) -> Res<Account> {
    let dirs = st.dirs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let client_token = Settings::load(&dirs).device_id;
        let (session, token) = drakestar_mc::ely::authenticate(&username, &password, &totp, &client_token).map_err(s)?;
        Accounts::new(&dirs).add_elyby(&session, &token).map_err(s)
    }).await.map_err(|_| "No se pudo completar el acceso Ely.by.".to_string())?
}
#[tauri::command]
fn account_remove(st: State<'_, AppState>, id: String) -> Res<()> {
    Accounts::new(&st.dirs).remove(&id).map_err(s)
}
#[tauri::command]
fn account_set_default(st: State<'_, AppState>, id: String) -> Res<()> {
    Accounts::new(&st.dirs).set_default(&id).map_err(s)
}

#[derive(Serialize, Clone)]
struct MsaEvent {
    phase: &'static str,
    message: String,
    account: Option<Account>,
}

/// Inicia el login de Microsoft: devuelve el codigo, abre el navegador solo y sondea en segundo plano (evento `msa`).
#[tauri::command]
async fn msa_start(app: AppHandle, st: State<'_, AppState>) -> Res<DeviceCode> {
    let dirs = st.dirs.clone();
    let client_id = Settings::load(&dirs).client_id();
    let cid = client_id.clone();
    let dc = tauri::async_runtime::spawn_blocking(move || msa::start(&cid)).await.map_err(s)?.map_err(s)?;
    let url = dc.verification_uri_complete.clone().unwrap_or_else(|| dc.verification_uri.clone());
    let _ = app.opener().open_url(&url, None::<&str>);

    let cancel = Arc::new(AtomicBool::new(false));
    *st.login_cancel.lock().unwrap() = Some(cancel.clone());
    let (code, interval, expires) = (dc.device_code.clone(), dc.interval, dc.expires_in);
    let app2 = app.clone();
    std::thread::spawn(move || {
        let emit = |phase: &'static str, message: String, account: Option<Account>| {
            let _ = app2.emit("msa", MsaEvent { phase, message, account });
        };
        let started = std::time::Instant::now();
        let mut wait = interval;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return emit("cancelled", "Login cancelado".into(), None);
            }
            if started.elapsed().as_secs() > expires {
                return emit("error", "El codigo caduco: vuelve a intentarlo.".into(), None);
            }
            std::thread::sleep(std::time::Duration::from_secs(wait));
            match msa::poll(&client_id, &code) {
                Ok(Poll::Pending(n)) => wait = n,
                Ok(Poll::Done(t)) => {
                    emit("working", "Verificando tu cuenta de Minecraft...".into(), None);
                    return match msa::minecraft_profile(&t.access_token).and_then(|p| Accounts::new(&dirs).add_microsoft(&p, &t.refresh_token)) {
                        Ok(acc) => {
                            support::app_log(&dirs, "INFO", &format!("cuenta Microsoft agregada: {}", acc.name));
                            emit("success", format!("Sesion iniciada como {}", acc.name), Some(acc))
                        }
                        Err(e) => {
                            support::app_log(&dirs, "ERROR", &format!("login Microsoft: {e}"));
                            emit("error", e.to_string(), None)
                        }
                    };
                }
                Err(e) => return emit("error", e.to_string(), None),
            }
        }
    });
    Ok(dc)
}

#[tauri::command]
fn msa_cancel(st: State<'_, AppState>) {
    if let Some(c) = st.login_cancel.lock().unwrap().take() {
        c.store(true, Ordering::SeqCst);
    }
}

// ---------- instancias ----------
#[tauri::command]
fn instances_list(st: State<'_, AppState>) -> Res<Vec<Instance>> {
    Instances::new(&st.dirs).try_list().map_err(s)
}
#[tauri::command]
fn memory_profile() -> drakestar_mc::memory::MemoryProfile {
    drakestar_mc::memory::MemoryProfile::detect()
}
#[tauri::command]
async fn instance_import_preview(st: State<'_, AppState>, source: String) -> Res<drakestar_mc::importing::Preview> {
    let dirs = st.dirs.clone();
    tauri::async_runtime::spawn_blocking(move || drakestar_mc::importing::preview(&dirs, std::path::Path::new(&source)).map_err(s)).await.map_err(s)?
}
#[tauri::command]
async fn instance_import(st: State<'_, AppState>, source: String) -> Res<Instance> {
    if st.busy.swap(true, Ordering::SeqCst) { return Err("Ya hay una partida o una importacion en curso.".into()); }
    let dirs = st.dirs.clone();
    let result = tauri::async_runtime::spawn_blocking(move || drakestar_mc::importing::import(&dirs, std::path::Path::new(&source)).map_err(s)).await.map_err(s);
    st.busy.store(false, Ordering::SeqCst);
    result?
}
#[tauri::command]
fn instance_save(st: State<'_, AppState>, instance: Instance) -> Res<Instance> {
    if st.busy.load(Ordering::SeqCst) { return Err("Espera a que termine la operación o cierra el juego antes de editar instancias.".into()); }
    let saved = Instances::new(&st.dirs).upsert(instance).map_err(s)?;
    if !saved.rust_mods {
        drakestar_mc::server::unstage_client_rust_mods(&st.dirs.instance(&saved.id));
    }
    Ok(saved)
}
#[tauri::command]
fn instance_delete(st: State<'_, AppState>, id: String) -> Res<()> {
    if st.busy.load(Ordering::SeqCst) { return Err("Espera a que termine la operación o cierra el juego antes de borrar instancias.".into()); }
    Instances::new(&st.dirs).remove(&id).map_err(s)
}
#[tauri::command]
async fn versions_supported(st: State<'_, AppState>) -> Res<Vec<String>> {
    let dirs = st.dirs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let m = manifest::load(&dirs).map_err(s)?;
        Ok(manifest::supported_releases(&m).into_iter().map(|e| e.id.clone()).collect())
    })
    .await
    .map_err(s)?
}

// ---------- catálogo por instancia ----------
#[tauri::command]
async fn catalog_search(st: State<'_, AppState>, instance: String, kind: drakestar_mc::catalog::Kind, query: String) -> Res<Vec<drakestar_mc::catalog::Hit>> {
    let inst = Instances::new(&st.dirs).get(&instance).map_err(s)?;
    tauri::async_runtime::spawn_blocking(move || drakestar_mc::catalog::search(&inst, kind, &query).map_err(s)).await.map_err(s)?
}
#[tauri::command]
fn catalog_list(st: State<'_, AppState>, instance: String) -> Res<Vec<drakestar_mc::catalog::Entry>> {
    let inst = Instances::new(&st.dirs).get(&instance).map_err(s)?;
    drakestar_mc::catalog::list(&st.dirs, &inst).map_err(s)
}
#[tauri::command]
async fn catalog_change(st: State<'_, AppState>, instance: String, kind: drakestar_mc::catalog::Kind, project: String, remove: bool) -> Res<Vec<drakestar_mc::catalog::Entry>> {
    let inst = Instances::new(&st.dirs).get(&instance).map_err(s)?;
    if st.busy.swap(true, Ordering::SeqCst) { return Err("Cierra el juego y espera a que termine la operación en curso.".into()); }
    let dirs = st.dirs.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        if remove { drakestar_mc::catalog::remove(&dirs, &inst, &project) }
        else { drakestar_mc::catalog::install(&dirs, &inst, kind, &project) }.map_err(s)
    }).await.map_err(s);
    st.busy.store(false, Ordering::SeqCst);
    result?
}

// ---------- jugar ----------
#[derive(Serialize, Clone)]
struct GameState {
    state: &'static str,
    message: String,
    code: Option<i32>,
    warnings: Vec<String>,
}

#[tauri::command]
fn play(app: AppHandle, st: State<'_, AppState>, instance_id: String, account_id: Option<String>) -> Res<()> {
    if st.busy.swap(true, Ordering::SeqCst) {
        return Err("Ya hay una partida o una instalacion en curso.".into());
    }
    let dirs = st.dirs.clone();
    let accounts = Accounts::new(&dirs);
    let account = match account_id.and_then(|id| accounts.get(&id)).or_else(|| accounts.default_account()) {
        Some(a) => a,
        None => {
            st.busy.store(false, Ordering::SeqCst);
            return Err("Agrega una cuenta (Microsoft o sin premium) para jugar.".into());
        }
    };
    let inst = Instances::new(&dirs).get(&instance_id).map_err(|e| {
        st.busy.store(false, Ordering::SeqCst);
        s(e)
    })?;
    let mut settings = Settings::load(&dirs);
    settings.last_instance = Some(inst.id.clone());
    let _ = settings.save(&dirs);

    let cancel = CancelFlag::default();
    *st.cancel.lock().unwrap() = cancel.clone();
    st.closing.store(false, Ordering::SeqCst);
    let app2 = app.clone();
    std::thread::spawn(move || {
        let st = app2.state::<AppState>();
        let emit = |state: &'static str, message: String, code: Option<i32>, warnings: Vec<String>| {
            let _ = app2.emit("game-state", GameState { state, message, code, warnings });
        };
        emit("preparing", format!("Preparando {}", inst.name), None, vec![]);
        let sink = Sink { app: app2.clone(), dirs: dirs.clone(), cancel: cancel.clone(), cur: Mutex::new((String::new(), String::new())) };
        let prepared = match play::prepare(&dirs, &inst, &account.id, &settings.client_id(), &sink) {
            Ok(p) => p,
            Err(e) => {
                support::app_log(&dirs, "ERROR", &format!("preparar {}: {e}", inst.id));
                emit(if cancel.is_cancelled() { "cancelled" } else { "error" }, e.to_string(), None, vec![]);
                st.busy.store(false, Ordering::SeqCst);
                return;
            }
        };
        if let Some(ls) = &prepared.server {
            emit("preparing", "Arrancando tu servidor local (la primera vez tarda)".into(), None, vec![]);
            support::app_log(&dirs, "INFO", &format!("servidor local de {} en el puerto {}", inst.id, ls.port));
            let dead = Arc::new(AtomicBool::new(false));
            let dead2 = dead.clone();
            let app_l = app2.clone();
            let sh = launch::spawn(
                &ls.plan,
                vec![],
                Some(ls.log_file.clone()),
                move |stream, line| {
                    let _ = app_l.emit("game-line", serde_json::json!({ "stream": stream, "line": format!("[servidor] {}", support::redact(line)) }));
                },
                move |_| dead2.store(true, Ordering::SeqCst),
            );
            let sh = match sh {
                Ok(h) => h,
                Err(e) => {
                    st.busy.store(false, Ordering::SeqCst);
                    emit("error", e.to_string(), None, vec![]);
                    return;
                }
            };
            *st.server.lock().unwrap() = Some(sh.clone());
            if let Err(e) = server::wait_ready(ls.port, std::time::Duration::from_secs(300), || !dead.load(Ordering::SeqCst), || cancel.is_cancelled()) {
                sh.kill();
                *st.server.lock().unwrap() = None;
                support::app_log(&dirs, "ERROR", &format!("servidor local: {e}"));
                st.busy.store(false, Ordering::SeqCst);
                emit(if cancel.is_cancelled() { "cancelled" } else { "error" }, e.to_string(), None, vec![]);
                return;
            }
        }
        support::app_log(&dirs, "INFO", &format!("lanzando {} ({}) con Java {}", inst.id, prepared.version_id, prepared.java_major));
        let started = std::time::SystemTime::now();
        let (app3, d3, inst3, game_dir) = (app2.clone(), dirs.clone(), inst.clone(), prepared.game_dir.clone());
        let secrets = vec![prepared.session.access_token.clone()];
        let log_file = prepared.game_dir.join("logs").join("launcher-session.log");
        let handle = launch::spawn(
            &prepared.plan,
            secrets,
            Some(log_file),
            {
                let app = app2.clone();
                move |stream, line| {
                    let _ = app.emit("game-line", serde_json::json!({ "stream": stream, "line": support::redact(line) }));
                }
            },
            move |code| {
                let st = app3.state::<AppState>();
                let crashed = !st.closing.swap(false, Ordering::SeqCst) && code != Some(0);
                *st.game.lock().unwrap() = None;
                if let Some(sv) = st.server.lock().unwrap().take() {
                    sv.kill();
                }
                st.busy.store(false, Ordering::SeqCst);
                support::app_log(&d3, "INFO", &format!("el juego termino ({code:?})"));
                let _ = app3.emit("game-state", GameState { state: if crashed { "crashed" } else { "exited" }, message: String::new(), code, warnings: vec![] });
                if crashed {
                    let _ = started;
                    let ctx = support::Context { app_version: env!("CARGO_PKG_VERSION").into(), reason: "crash".into(), instance: Some(inst3.id.clone()), minecraft: Some(inst3.mc.clone()), exit_code: code, game_dir: Some(game_dir) };
                    if let Ok(zip) = support::bundle(&d3, &ctx) {
                        let settings = Settings::load(&d3);
                        let sent = if settings.send_reports {
                            support::upload(&zip, &settings.report_endpoint(), "", &settings.device_id, env!("CARGO_PKG_VERSION")).is_ok()
                        } else {
                            false
                        };
                        let _ = app3.emit("report", serde_json::json!({ "path": zip.to_string_lossy(), "sent": sent }));
                    }
                }
            },
        );
        match handle {
            Ok(h) => {
                *st.game.lock().unwrap() = Some(h);
                emit("running", String::new(), None, prepared.warnings);
            }
            Err(e) => {
                if let Some(sv) = st.server.lock().unwrap().take() {
                    sv.kill();
                }
                support::app_log(&dirs, "ERROR", &format!("spawn: {e}"));
                st.busy.store(false, Ordering::SeqCst);
                emit("error", e.to_string(), None, vec![]);
            }
        }
    });
    Ok(())
}

#[tauri::command]
fn play_cancel(st: State<'_, AppState>) {
    st.cancel.lock().unwrap().cancel();
}
#[tauri::command]
fn game_kill(st: State<'_, AppState>) {
    if let Some(g) = st.game.lock().unwrap().as_ref() {
        st.closing.store(true, Ordering::SeqCst);
        g.kill();
    }
}

// ---------- soporte y logs ----------
fn newest_existing_file(candidates: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    candidates
        .iter()
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
        .cloned()
}

/// Directorio activo de logs/crashes de una instancia (elige entre la raiz JVM y `horizon-home/` segun la sesion mas reciente).
fn instance_game_dir(dirs: &Dirs, id: &str) -> std::path::PathBuf {
    let base = dirs.instance(id);
    let hz_home = drakestar_mc::horizon::paths(dirs, id).home;
    let base_log = newest_existing_file(&[base.join("logs/launcher-session.log"), base.join("logs/latest.log")]);
    let hz_log = newest_existing_file(&[hz_home.join("logs/launcher-session.log"), hz_home.join("logs/latest.log")]);
    match (base_log, hz_log) {
        (Some(b), Some(h)) => {
            let bt = b.metadata().and_then(|m| m.modified()).ok();
            let ht = h.metadata().and_then(|m| m.modified()).ok();
            if ht > bt { hz_home } else { base }
        }
        (None, Some(_)) => hz_home,
        _ => base,
    }
}

fn game_log_path(dirs: &Dirs, id: &str) -> std::path::PathBuf {
    let gdir = instance_game_dir(dirs, id);
    let logs = gdir.join("logs");
    let session = logs.join("launcher-session.log");
    let latest = logs.join("latest.log");
    newest_existing_file(&[session.clone(), latest]).unwrap_or(session)
}

#[tauri::command]
fn logs_read(st: State<'_, AppState>, source: String, instance: Option<String>, max_lines: usize) -> Vec<String> {
    let path = match (source.as_str(), instance) {
        ("game", Some(id)) if safe_id(&id) => game_log_path(&st.dirs, &id),
        _ => support::log_dir(&st.dirs).join("launcher.log"),
    };
    let path = if source == "launcher" {
        // el log del dia mas reciente
        std::fs::read_dir(support::log_dir(&st.dirs)).ok().and_then(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|x| x.to_str()) == Some("log")).max()).unwrap_or(path)
    } else {
        path
    };
    let text = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines.min(2000));
    lines[start..].iter().map(|l| support::redact(l)).collect()
}

/// Crea un reporte de soporte; si `send` y hay recolector, lo envia.
#[tauri::command]
async fn support_report(st: State<'_, AppState>, instance: Option<String>, send: bool) -> Res<serde_json::Value> {
    let dirs = st.dirs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let inst = instance.as_deref().and_then(|id| Instances::new(&dirs).get(id).ok());
        let ctx = support::Context {
            app_version: env!("CARGO_PKG_VERSION").into(),
            reason: "manual".into(),
            instance: inst.as_ref().map(|i| i.id.clone()),
            minecraft: inst.as_ref().map(|i| i.mc.clone()),
            exit_code: None,
            game_dir: inst.as_ref().map(|i| instance_game_dir(&dirs, &i.id)),
        };
        let zip = support::bundle(&dirs, &ctx).map_err(s)?;
        let mut sent = false;
        if send {
            let st = Settings::load(&dirs);
            support::upload(&zip, &st.report_endpoint(), "", &st.device_id, env!("CARGO_PKG_VERSION")).map_err(s)?;
            sent = true;
        }
        Ok(serde_json::json!({ "path": zip.to_string_lossy(), "sent": sent }))
    })
    .await
    .map_err(s)?
}

/// Carpeta a abrir; una instancia debe existir en el catalogo o en disco (no se crean carpetas huerfanas para ids inexistentes ni se cae a la raiz con un id invalido).
fn folder_path(dirs: &Dirs, kind: &str, id: Option<&str>) -> Res<std::path::PathBuf> {
    let path = match (kind, id) {
        ("instance", Some(id)) if safe_id(id) => {
            let p = dirs.instance(id);
            if !p.is_dir() && Instances::new(dirs).get(id).is_err() {
                return Err(format!("la instancia '{id}' no existe"));
            }
            std::fs::create_dir_all(&p).map_err(s)?;
            return Ok(p);
        }
        ("instance", _) => return Err("id de instancia inválido".into()),
        ("logs", _) => support::log_dir(dirs),
        ("support", _) => dirs.root().join("support"),
        ("rust-mods", _) => dirs.rust_mods(),
        _ => dirs.root().to_path_buf(),
    };
    std::fs::create_dir_all(&path).map_err(s)?;
    Ok(path)
}

#[tauri::command]
fn open_folder(app: AppHandle, st: State<'_, AppState>, kind: String, id: Option<String>) -> Res<()> {
    let path = folder_path(&st.dirs, &kind, id.as_deref())?;
    app.opener().open_path(path.to_string_lossy().to_string(), None::<&str>).map_err(s)
}

#[tauri::command]
fn open_url(app: AppHandle, url: String) -> Res<()> {
    if !url.starts_with("https://") {
        return Err("solo https".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(s)
}

mod horizon;
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            let dir = match std::env::var_os("DRAKESTAR_DATA_DIR") {
                Some(d) => std::path::PathBuf::from(d),
                None => app.path().app_data_dir()?,
            };
            std::fs::create_dir_all(&dir)?;
            let dirs = Dirs::new(dir);
            support::install_panic_hook(dirs.clone());
            support::rotate(&dirs, 14);
            support::app_log(&dirs, "INFO", &format!("DrakeStar {} arranca ({} {})", env!("CARGO_PKG_VERSION"), drakestar_mc::os_name(), drakestar_mc::arch_name()));
            app.manage(AppState { dirs, cancel: Mutex::new(CancelFlag::default()), game: Mutex::new(None), server: Mutex::new(None), login_cancel: Mutex::new(None), busy: AtomicBool::new(false), closing: AtomicBool::new(false) });
            Ok(())
        })
        .on_window_event(|w, ev| {
            // al cerrar el launcher no se deja un servidor local huerfano
            if let tauri::WindowEvent::Destroyed = ev {
                if let Some(sv) = w.app_handle().state::<AppState>().server.lock().unwrap().take() {
                    sv.kill();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_info, settings_get, settings_set, accounts_list, account_add_offline, account_add_elyby, account_remove, account_set_default,
            msa_start, msa_cancel, instances_list, memory_profile, instance_import_preview, instance_import, instance_save, instance_delete, versions_supported,
            catalog_search, catalog_list, catalog_change, play, play_cancel, game_kill, logs_read, support_report, open_folder, open_url,
            horizon::horizon_status, horizon::horizon_install, horizon::horizon_play, horizon::horizon_stop
        ])
        .run(tauri::generate_context!())
        .expect("error al ejecutar DrakeStar");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_path_no_crea_instancias_ni_cae_a_la_raiz() {
        let tmp = std::env::temp_dir().join(format!("dsl-folder-{}", std::process::id()));
        let dirs = Dirs::new(tmp.clone());
        assert!(folder_path(&dirs, "instance", Some("fantasma")).is_err());
        assert!(!dirs.instance("fantasma").exists());
        assert!(folder_path(&dirs, "instance", Some("../x")).is_err());
        assert!(folder_path(&dirs, "instance", None).is_err());
        // Una instancia registrada en instances.json (aun antes del 1er JUGAR) crea y devuelve su carpeta:
        assert_eq!(folder_path(&dirs, "instance", Some("drakescraft")).unwrap(), dirs.instance("drakescraft"));
        assert!(dirs.instance("drakescraft").is_dir());
        std::fs::create_dir_all(dirs.instance("t2")).unwrap();
        assert_eq!(folder_path(&dirs, "instance", Some("t2")).unwrap(), dirs.instance("t2"));
        assert!(folder_path(&dirs, "support", None).unwrap().is_dir());
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn game_log_and_game_dir_resolve_horizon_home_when_newer_or_only_present() {
        let tmp = std::env::temp_dir().join(format!("dsl-hz-logs-{}", std::process::id()));
        let dirs = Dirs::new(tmp.clone());
        let id = "drakescraft";
        let base = dirs.instance(id);
        let hz_home = drakestar_mc::horizon::paths(&dirs, id).home;

        // 1) Sin logs: apunta por defecto al directorio JVM de la instancia
        assert_eq!(instance_game_dir(&dirs, id), base);
        assert_eq!(game_log_path(&dirs, id), base.join("logs/launcher-session.log"));

        // 2) Solo existe una sesion de Horizon en horizon-home/logs/
        std::fs::create_dir_all(hz_home.join("logs")).unwrap();
        let hz_session = hz_home.join("logs/launcher-session.log");
        std::fs::write(&hz_session, "horizon native boot\n").unwrap();
        assert_eq!(instance_game_dir(&dirs, id), hz_home);
        assert_eq!(game_log_path(&dirs, id), hz_session);

        // 3) Si luego corre una sesion JVM en instances/<id>/logs/, toma la mas reciente
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::create_dir_all(base.join("logs")).unwrap();
        let jvm_session = base.join("logs/launcher-session.log");
        std::fs::write(&jvm_session, "jvm boot\n").unwrap();
        assert_eq!(instance_game_dir(&dirs, id), base);
        assert_eq!(game_log_path(&dirs, id), jvm_session);

        // 4) Si vuelve a correr Horizon, vuelve a preferir horizon-home
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&hz_session, "horizon second run\n").unwrap();
        assert_eq!(instance_game_dir(&dirs, id), hz_home);
        assert_eq!(game_log_path(&dirs, id), hz_session);

        let _ = std::fs::remove_dir_all(tmp);
    }
}
