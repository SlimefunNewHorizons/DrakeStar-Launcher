//! Servidor local gestionado (Purpur) para jugar en solitario/LAN con plugins: el launcher lo baja, lo arranca y entra solo.

use crate::launch::Plan;
use crate::progress::ProgressSink;
use crate::{Dirs, McError, McResult};
use md5::{Digest, Md5};
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PURPUR: &str = "https://api.purpurmc.org/v2/purpur";

/// Carpeta del servidor de una instancia (mundo, plugins, config).
pub fn dir(d: &Dirs, inst_id: &str) -> PathBuf {
    d.instance(inst_id).join("server")
}

/// Java mayor que pide el servidor para una version de Minecraft.
pub fn java_major(mc: &str) -> u32 {
    let mut it = mc.split('.');
    let _ = it.next();
    let minor: u32 = it.next().and_then(|m| m.parse().ok()).unwrap_or(21);
    // 1.20.5+ y 1.21.x -> 21; 26.x en adelante -> 25
    if mc.starts_with("1.") {
        if minor >= 21 || (minor == 20 && mc.split('.').nth(2).and_then(|p| p.parse::<u32>().ok()).unwrap_or(0) >= 5) { 21 } else { 17 }
    } else {
        25
    }
}

#[derive(serde::Deserialize)]
struct Latest {
    build: String,
    md5: String,
}

/// Baja (una vez) el jar de Purpur de la version y verifica su MD5. Devuelve la ruta.
pub fn ensure_purpur(d: &Dirs, inst_id: &str, mc: &str, sink: &dyn ProgressSink) -> McResult<PathBuf> {
    let sdir = dir(d, inst_id);
    std::fs::create_dir_all(&sdir)?;
    let latest: Latest = ureq::get(&format!("{PURPUR}/{mc}/latest")).timeout(Duration::from_secs(30)).call().map_err(|e| McError::Net(format!("Purpur {mc}: {e}")))?.into_json().map_err(|e| McError::Json(e.to_string()))?;
    let jar = sdir.join(format!("purpur-{mc}-{}.jar", latest.build));
    if jar.exists() && md5_hex(&std::fs::read(&jar)?).eq_ignore_ascii_case(&latest.md5) {
        return Ok(jar);
    }
    sink.stage("server", &format!("Descargando el servidor Purpur {mc} (solo la primera vez)"));
    let mut buf = vec![];
    ureq::get(&format!("{PURPUR}/{mc}/{}/download", latest.build)).timeout(Duration::from_secs(300)).call().map_err(|e| McError::Net(format!("Purpur {mc}: {e}")))?.into_reader().read_to_end(&mut buf)?;
    if !md5_hex(&buf).eq_ignore_ascii_case(&latest.md5) {
        return Err(McError::Invalid("el MD5 del jar de Purpur no coincide".into()));
    }
    // jars viejos fuera
    if let Ok(rd) = std::fs::read_dir(&sdir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("purpur-") && n.ends_with(".jar") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    crate::write_atomic(&jar, &buf)?;
    Ok(jar)
}

#[derive(serde::Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}
#[derive(serde::Deserialize)]
struct GhRel {
    assets: Vec<GhAsset>,
}

/// El monolito DrakesPurpur (Purpur + nucleo Drakes + 9 suites con Slimefun y los 94 addons) existe solo para 26.x.
pub fn is_monolith(mc: &str) -> bool {
    mc.starts_with("26.")
}

/// Baja el jar del ultimo release estable de DrakesPurpur (`purpur-paperclip-*.jar`), comprobando el tamano publicado.
pub fn ensure_drakespurpur(d: &Dirs, inst_id: &str, sink: &dyn ProgressSink) -> McResult<PathBuf> {
    let sdir = dir(d, inst_id);
    std::fs::create_dir_all(&sdir)?;
    if let Some(src) = std::env::var_os("DRAKESTAR_PURPUR_JAR").filter(|v| !v.is_empty()) {
        return local_purpur(&sdir, Path::new(&src)).map_err(Into::into);
    }
    let mut req = ureq::get("https://api.github.com/repos/SlimefunNewHorizons/DrakesPurpur/releases/latest")
        .set("User-Agent", "SlimefunNewHorizons/DrakeStar-Launcher")
        .timeout(Duration::from_secs(30));
    // la API sin token admite 60 consultas/h por IP (403 en CI o detras de un NAT compartido)
    if let Ok(t) = std::env::var("GITHUB_TOKEN") {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    let rel: GhRel = match req.call() {
        Ok(r) => r.into_json().map_err(|e| McError::Json(e.to_string()))?,
        // sin red o sin cuota: se juega con el jar ya descargado en vez de abortar
        Err(e) => match cached_jar(&sdir) {
            Some(j) => {
                sink.log(&format!("DrakesPurpur: no se pudo comprobar la ultima version ({e}); se usa {}", j.display()));
                return Ok(j);
            }
            None => return Err(McError::Net(format!("DrakesPurpur: {e}"))),
        },
    };
    let a = rel.assets.iter().find(|a| a.name.starts_with("purpur-paperclip-") && a.name.ends_with(".jar")).ok_or_else(|| McError::NotFound("el release de DrakesPurpur no trae el jar".into()))?;
    let jar = sdir.join(&a.name);
    if std::fs::metadata(&jar).map(|m| m.len()).unwrap_or(0) != a.size {
        sink.stage("server", "Descargando DrakesPurpur (~95 MB, solo la primera vez)");
        drakestar_net::download_direct(&a.browser_download_url, &jar)?;
        if std::fs::metadata(&jar).map(|m| m.len()).unwrap_or(0) != a.size {
            let _ = std::fs::remove_file(&jar);
            return Err(McError::Invalid("el jar de DrakesPurpur se descargo incompleto".into()));
        }
    }
    if let Ok(rd) = std::fs::read_dir(&sdir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("purpur-") && n.ends_with(".jar") && n != a.name {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(jar)
}

/// Nombre del DrakesPurpur modificado (con el cargador de mods Rust) dentro de `rust-mods/`.
pub const RUST_SERVER_JAR: &str = "drakespurpur-rust-mods.jar";

fn is_rust_lib(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".dll") || n.ends_with(".so") || n.ends_with(".dylib")
}

fn is_rust_loader(name: &str) -> bool {
    name.starts_with("drakes-rust-loader") && name.ends_with(".jar")
}

fn remove_matching(dir: &std::path::Path, keep: impl Fn(&str) -> bool) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_file() && keep(&e.file_name().to_string_lossy()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Copia el DrakesPurpur modificado de `rust-mods/` a la carpeta del servidor (en cada arranque, por si se actualizó).
pub fn ensure_rust_server(d: &Dirs, inst_id: &str) -> McResult<PathBuf> {
    let src = d.rust_mods().join(RUST_SERVER_JAR);
    if !src.is_file() {
        return Err(McError::NotFound(format!("el servidor con mods Rust: copia el DrakesPurpur modificado en {}", src.display())));
    }
    let sdir = dir(d, inst_id);
    std::fs::create_dir_all(&sdir)?;
    let jar = sdir.join(RUST_SERVER_JAR);
    std::fs::copy(&src, &jar)?;
    Ok(jar)
}

/// Deja en `server/mods/` exactamente los mods Rust de `rust-mods/`. Devuelve sus nombres, ordenados.
/// Solo toca bibliotecas (.dll/.so/.dylib): otros archivos de `mods/` se respetan.
pub fn stage_rust_mods(d: &Dirs, inst_id: &str) -> McResult<Vec<String>> {
    sync_matching(&d.rust_mods(), &dir(d, inst_id).join("mods"), is_rust_lib)
}

/// Cliente: el Drakes Rust Loader (`drakes-rust-loader-*.jar`) a `mods/` y los mods Rust a `rustmods/`, ambos sacados
/// de `rust-mods/`. Devuelve (mods, jars del loader). Los demás archivos de `mods/` (Fabric API...) no se tocan.
pub fn stage_client_rust_mods(d: &Dirs, game_dir: &std::path::Path) -> McResult<(Vec<String>, Vec<String>)> {
    let libs = sync_matching(&d.rust_mods(), &game_dir.join("rustmods"), is_rust_lib)?;
    let loader = sync_matching(&d.rust_mods(), &game_dir.join("mods"), is_rust_loader)?;
    Ok((libs, loader))
}

/// Remove the staged Drakes Rust Loader jar from `mods/` and Rust libraries from `rustmods/`
/// when Rust mods are disabled on an instance, leaving all other mods untouched.
pub fn unstage_client_rust_mods(game_dir: &std::path::Path) {
    remove_matching(&game_dir.join("mods"), is_rust_loader);
    remove_matching(&game_dir.join("rustmods"), is_rust_lib);
}

/// Deja en `dst` exactamente los archivos de `src` que cumplen `keep` (los de `dst` que no lo cumplen se respetan).
fn sync_matching(src: &std::path::Path, dst: &std::path::Path, keep: impl Fn(&str) -> bool) -> McResult<Vec<String>> {
    std::fs::create_dir_all(src)?;
    std::fs::create_dir_all(dst)?;
    let names = |p: &std::path::Path| -> McResult<Vec<String>> {
        let mut v: Vec<String> = std::fs::read_dir(p)?
            .flatten()
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| keep(n))
            .collect();
        v.sort();
        Ok(v)
    };
    let wanted = names(&src)?;
    for old in names(&dst)? {
        if !wanted.contains(&old) {
            std::fs::remove_file(dst.join(&old))?;
        }
    }
    for n in &wanted {
        std::fs::copy(src.join(n), dst.join(n))?;
    }
    Ok(wanted)
}

/// Copia un jar local de DrakesPurpur a la carpeta del servidor (nombre `purpur-paperclip-*` para que `cached_jar` lo reconozca).
fn local_purpur(sdir: &Path, src: &Path) -> std::io::Result<PathBuf> {
    let name = src.file_name().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "DRAKESTAR_PURPUR_JAR sin nombre de archivo"))?.to_string_lossy();
    let name = if name.starts_with("purpur-paperclip-") { name.into_owned() } else { format!("purpur-paperclip-{name}") };
    std::fs::create_dir_all(sdir)?;
    let dest = sdir.join(&name);
    if src != dest {
        std::fs::copy(src, &dest)?;
    }
    if let Ok(rd) = std::fs::read_dir(sdir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("purpur-") && n.ends_with(".jar") && n != name {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(dest)
}

/// Jar de DrakesPurpur ya descargado en la carpeta del servidor (el mas reciente si hubiera varios).
fn cached_jar(sdir: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(sdir).ok()?;
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("purpur-paperclip-") && e.file_name().to_string_lossy().ends_with(".jar"))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

fn md5_hex(b: &[u8]) -> String {
    Md5::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// Escribe `eula.txt` y fija en `server.properties` solo lo necesario (respeta lo que el usuario cambie).
/// `lan` abre el puerto a la red local; si no, solo escucha en 127.0.0.1.
pub fn configure(d: &Dirs, inst_id: &str, port: u16, lan: bool) -> McResult<()> {
    let sdir = dir(d, inst_id);
    std::fs::create_dir_all(&sdir)?;
    std::fs::write(sdir.join("eula.txt"), "eula=true\n")?;
    let path = sdir.join("server.properties");
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let ip = if lan { "" } else { "127.0.0.1" };
    let want = [("server-port", port.to_string()), ("server-ip", ip.to_string()), ("online-mode", "false".into()), ("motd", "DrakeStar local".into()), ("enable-query", "false".into()), ("enable-rcon", "false".into()), ("view-distance", "8".into())];
    let mut lines: Vec<String> = old.lines().map(|s| s.to_string()).collect();
    for (k, v) in want {
        let prefix = format!("{k}=");
        // puerto/ip/online-mode siempre se imponen; el resto solo si no estaban
        let force = matches!(k, "server-port" | "server-ip" | "online-mode" | "enable-rcon");
        match lines.iter().position(|l| l.starts_with(&prefix)) {
            Some(i) if force => lines[i] = format!("{k}={v}"),
            Some(_) => {}
            None => lines.push(format!("{k}={v}")),
        }
    }
    std::fs::write(path, lines.join("\n") + "\n")?;
    Ok(())
}

/// Plan para arrancar el servidor sin ventana.
pub fn plan(d: &Dirs, inst_id: &str, jar: &std::path::Path, java_bin: PathBuf, xmx_mb: u32) -> Plan {
    Plan {
        program: java_bin,
        args: vec![format!("-Xmx{xmx_mb}M"), format!("-Xms{}M", (xmx_mb / 4).max(512)), "--enable-native-access=ALL-UNNAMED".into(), "-jar".into(), jar.to_string_lossy().into_owned(), "--nogui".into()],
        cwd: dir(d, inst_id),
        envs: Default::default(),
    }
}

/// Espera a que el servidor acepte conexiones. `alive` corta la espera si el proceso murio.
pub fn wait_ready(port: u16, timeout: Duration, alive: impl Fn() -> bool, cancelled: impl Fn() -> bool) -> McResult<()> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if cancelled() {
            return Err(McError::Cancelled);
        }
        if !alive() {
            return Err(McError::Invalid("el servidor local se cerro antes de abrir el puerto (mira Registros)".into()));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(McError::Invalid("el servidor local tardo demasiado en arrancar".into()))
}

/// Primer puerto libre desde `start`.
pub fn free_port(start: u16) -> u16 {
    (start..start.saturating_add(50)).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()).unwrap_or(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_por_version() {
        assert_eq!(java_major("1.21.1"), 21);
        assert_eq!(java_major("1.20.4"), 17);
        assert_eq!(java_major("1.20.6"), 21);
        assert_eq!(java_major("26.2"), 25);
    }

    #[test]
    fn cached_jar_solo_toma_el_paperclip() {
        let t = std::env::temp_dir().join(format!("dsmc-cache-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        assert_eq!(cached_jar(&t), None);
        std::fs::write(t.join("server-otro.jar"), b"x").unwrap();
        std::fs::write(t.join("purpur-paperclip-26.2.build.140-stable.jar.part"), b"x").unwrap();
        assert_eq!(cached_jar(&t), None);
        std::fs::write(t.join("purpur-paperclip-26.2.build.140-stable.jar"), b"x").unwrap();
        assert_eq!(cached_jar(&t), Some(t.join("purpur-paperclip-26.2.build.140-stable.jar")));
        let src = t.join("b141.jar");
        std::fs::write(&src, b"b141").unwrap();
        let dest = local_purpur(&t, &src).unwrap();
        assert_eq!(dest, t.join("purpur-paperclip-b141.jar"));
        assert!(!t.join("purpur-paperclip-26.2.build.140-stable.jar").exists());
        assert_eq!(cached_jar(&t), Some(dest));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn configure_impone_lo_necesario_y_respeta_el_resto() {
        let t = std::env::temp_dir().join(format!("dsmc-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let d = Dirs::new(&t);
        std::fs::create_dir_all(dir(&d, "x")).unwrap();
        std::fs::write(dir(&d, "x").join("server.properties"), "view-distance=16\nonline-mode=true\nserver-port=1\n").unwrap();
        configure(&d, "x", 25599, false).unwrap();
        let p = std::fs::read_to_string(dir(&d, "x").join("server.properties")).unwrap();
        assert!(p.contains("view-distance=16") && p.contains("online-mode=false") && p.contains("server-port=25599") && p.contains("server-ip=127.0.0.1"));
        assert_eq!(std::fs::read_to_string(dir(&d, "x").join("eula.txt")).unwrap(), "eula=true\n");
        // Cambiar el selector a LAN reescribe server-ip vacío (todas las interfaces).
        configure(&d, "x", 25599, true).unwrap();
        let p = std::fs::read_to_string(dir(&d, "x").join("server.properties")).unwrap();
        assert!(p.lines().any(|l| l == "server-ip=") && !p.contains("127.0.0.1"));
        let _ = std::fs::remove_dir_all(&t);
    }

    fn tmp_dirs(tag: &str) -> Dirs {
        let t = std::env::temp_dir().join(format!("dsmc-rust-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        Dirs::new(&t)
    }

    #[test]
    fn rust_server_jar_comes_from_rust_mods_folder() {
        let d = tmp_dirs("jar");
        let err = ensure_rust_server(&d, "x").unwrap_err().to_string();
        assert!(err.contains("rust-mods"), "{err}");
        std::fs::create_dir_all(d.rust_mods()).unwrap();
        std::fs::write(d.rust_mods().join(RUST_SERVER_JAR), b"jar-v1").unwrap();
        let jar = ensure_rust_server(&d, "x").unwrap();
        assert_eq!(jar, dir(&d, "x").join(RUST_SERVER_JAR));
        assert_eq!(std::fs::read(&jar).unwrap(), b"jar-v1");
        std::fs::write(d.rust_mods().join(RUST_SERVER_JAR), b"jar-v2").unwrap();
        assert_eq!(std::fs::read(ensure_rust_server(&d, "x").unwrap()).unwrap(), b"jar-v2");
        let _ = std::fs::remove_dir_all(d.root());
    }

    #[test]
    fn stage_client_rust_mods_copies_loader_and_libraries() {
        let d = tmp_dirs("client");
        std::fs::create_dir_all(d.rust_mods()).unwrap();
        for f in ["create_rs.dll", "drakes-rust-loader-0.1.0.jar", "leeme.txt", RUST_SERVER_JAR] {
            std::fs::write(d.rust_mods().join(f), f.as_bytes()).unwrap();
        }
        let game = d.root().join("game");
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("mods").join("fabric-api-0.161.0.jar"), b"api").unwrap();
        std::fs::write(game.join("mods").join("drakes-rust-loader-0.0.9.jar"), b"vieja").unwrap();
        let (libs, loader) = stage_client_rust_mods(&d, &game).unwrap();
        assert_eq!(libs, vec!["create_rs.dll"]);
        assert_eq!(loader, vec!["drakes-rust-loader-0.1.0.jar"]);
        assert!(game.join("rustmods").join("create_rs.dll").is_file());
        assert!(game.join("mods").join("drakes-rust-loader-0.1.0.jar").is_file());
        // La versión vieja del loader se va; Fabric API y el jar del server no se tocan ni se copian.
        assert!(!game.join("mods").join("drakes-rust-loader-0.0.9.jar").exists());
        assert!(game.join("mods").join("fabric-api-0.161.0.jar").is_file());
        assert!(!game.join("mods").join(RUST_SERVER_JAR).exists());
        let _ = std::fs::remove_dir_all(d.root());
    }

    #[test]
    fn unstage_client_rust_mods_removes_loader_and_libs_only() {
        let d = tmp_dirs("unstage");
        std::fs::create_dir_all(d.rust_mods()).unwrap();
        for f in ["create_rs.dll", "otro.so", "drakes-rust-loader-0.1.0.jar"] {
            std::fs::write(d.rust_mods().join(f), f.as_bytes()).unwrap();
        }
        let game = d.root().join("game");
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("mods").join("fabric-api-0.161.0.jar"), b"api").unwrap();
        stage_client_rust_mods(&d, &game).unwrap();
        std::fs::write(game.join("rustmods").join("notes.txt"), b"keep").unwrap();

        unstage_client_rust_mods(&game);

        assert!(!game.join("mods").join("drakes-rust-loader-0.1.0.jar").exists());
        assert!(game.join("mods").join("fabric-api-0.161.0.jar").is_file());
        assert!(!game.join("rustmods").join("create_rs.dll").exists());
        assert!(!game.join("rustmods").join("otro.so").exists());
        assert!(game.join("rustmods").join("notes.txt").is_file());
        let _ = std::fs::remove_dir_all(d.root());
    }

    #[test]
    fn stage_rust_mods_copies_libraries_and_drops_removed_ones() {
        let d = tmp_dirs("mods");
        std::fs::create_dir_all(d.rust_mods()).unwrap();
        for f in ["create_rs.dll", "otro.so", "leeme.txt", RUST_SERVER_JAR] {
            std::fs::write(d.rust_mods().join(f), f.as_bytes()).unwrap();
        }
        assert_eq!(stage_rust_mods(&d, "x").unwrap(), vec!["create_rs.dll", "otro.so"]);
        let mods = dir(&d, "x").join("mods");
        assert!(mods.join("create_rs.dll").is_file() && mods.join("otro.so").is_file());
        assert!(!mods.join("leeme.txt").exists());
        std::fs::write(mods.join("config.txt"), b"del usuario").unwrap();
        std::fs::remove_file(d.rust_mods().join("otro.so")).unwrap();
        assert_eq!(stage_rust_mods(&d, "x").unwrap(), vec!["create_rs.dll"]);
        assert!(!mods.join("otro.so").exists());
        assert!(mods.join("config.txt").is_file());
        let _ = std::fs::remove_dir_all(d.root());
    }

    #[test]
    fn wait_ready_detecta_puerto_y_proceso_muerto() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(wait_ready(port, Duration::from_secs(3), || true, || false).is_ok());
        drop(l);
        assert!(wait_ready(port, Duration::from_secs(3), || false, || false).is_err());
    }
}
