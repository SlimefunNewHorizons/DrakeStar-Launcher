//! Motor alternativo: el cliente nativo de Horizon (26.3) para el modo DrakesRust.
//!
//! Horizon (github.com/horizon-rust/horizon, espejado en gitlab.com/horizon-rust/horizon,
//! LGPL-3.0+) es un cliente de Minecraft reescrito en Rust. No se linkea: el
//! launcher usa el paquete oficial empaquetado dentro de sus instaladores o,
//! si no está, lo baja del espejo propio con el SHA-256 fijado en
//! `horizon-bundle.json`, prepara los recursos con `horizon-prepare` (modo
//! launcher de terceros) desde los archivos que ya descargamos de Mojang, y lo
//! ejecuta como proceso aparte.
//!
//! Límites sabidos:
//! - el singleplayer corre en 26.3; para el servidor 26.2 propio hace falta el
//!   adaptador experimental (`HORIZON_OLDER_SERVERS=1`), que ellos marcaron
//!   como no validado para online-mode.
//! - `horizon-prepare` corre los exporters de Mojang: pide un **JDK** (con
//!   `javac`), no el JRE con el que jugamos.
//! - El empaquetado depende de la plataforma: Linux publica `.tar.gz`
//!   (`horizon-linux-x86_64.tar.gz`) y Windows/macOS publican `.zip`
//!   (`horizon-windows-x64.zip`, `horizon-windows-arm64.zip`,
//!   `horizon-macos-arm64.zip`, `horizon-macos-x64.zip`). Los formatos se
//!   extraen con las mismas librerías Rust (`tar`/`flate2`/`zip`), sin
//!   depender de que haya un `tar` externo (en Windows no se puede asumir).
//! - Horizon no tiene opción de título de ventana: en Linux se renombra por
//!   fuera con wmctrl (X11) y por eso el plan fuerza el backend X11; en Wayland
//!   puro, y en Windows/macOS, el título se queda como está.

use crate::error::{McError, McResult};
use crate::version::VersionJson;
use crate::launch::Plan;
use crate::{Dirs, ProgressSink};
use drakestar_net::download_verified;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Título que se le pone a la ventana del juego.
pub const WINDOW_TITLE: &str = "DrakeStar 26.3(RUST) by Horizon";

/// Versión de Minecraft que juega el cliente nativo (los recursos se preparan
/// de esa versión; el resto se adapta).
pub const MC_NATIVE: &str = "26.3";

/// Mayor de Java que pide `horizon-prepare` (los exporters usan `javac`).
pub const PREPARE_JAVA: u32 = 25;

/// Binario por plataforma (en Windows llevan extensión).
#[cfg(windows)]
pub const CLIENT_BIN: &str = "horizon-client.exe";
#[cfg(not(windows))]
pub const CLIENT_BIN: &str = "horizon-client";
#[cfg(windows)]
pub const PREPARE_BIN: &str = "horizon-prepare.exe";
#[cfg(not(windows))]
pub const PREPARE_BIN: &str = "horizon-prepare";

/// Distancia de render por defecto: Horizon sugiere 12; 8 va sobrado en PCs
/// modestos (con 128 se vio un OOM) y deja margen con el resto abierto.
pub const DEFAULT_RENDER_DISTANCE: u32 = 8;

/// Dónde vive cada cosa.
pub struct Hz {
    /// Raíz compartida: binarios y recursos preparados (no son por instancia).
    pub shared: PathBuf,
    /// Saves/opciones/logs del jugador en esta instancia.
    pub home: PathBuf,
    /// Carpeta de juego: `saves/`, `options.txt`, `horizon-mods/` y los mods.
    /// El motor la usa como `--game-dir`; sin ella los usaría del directorio
    /// desde donde se lanza.
    pub game: PathBuf,
}

/// Solo la parte compartida (para instalar sin elegir instancia).
pub fn shared_dir(d: &Dirs) -> PathBuf {
    d.root().join("horizon")
}

pub fn paths(d: &Dirs, id: &str) -> Hz {
    let instance = d.instance(id);
    Hz {
        shared: shared_dir(d),
        home: instance.join("horizon-home"),
        game: instance,
    }
}

impl Hz {
    /// Carpeta del paquete de Horizon tal como se extrae: además de los
    /// binarios trae `research-lock.json`, que `horizon-prepare` exige junto
    /// al programa (o vía `--root`, que es lo que le pasamos).
    pub fn pkg(&self) -> PathBuf {
        self.shared.join("pkg")
    }
    pub fn client(&self) -> PathBuf {
        self.pkg().join(CLIENT_BIN)
    }
    pub fn prepare(&self) -> PathBuf {
        self.pkg().join(PREPARE_BIN)
    }
    /// Los recursos preparados se comparten por versión de Minecraft.
    pub fn resources(&self) -> PathBuf {
        self.shared.join("resources").join(MC_NATIVE)
    }
    pub fn installed(&self) -> bool {
        self.client().is_file() && self.prepare().is_file()
    }
    /// SHA-256 del paquete del que salió el motor instalado (lo escribe
    /// `install_archive`). Falta en instalaciones de launchers anteriores.
    fn installed_sha256(&self) -> Option<String> {
        std::fs::read_to_string(self.pkg().join(SHA_MARKER)).ok().map(|s| s.trim().to_string())
    }
    /// ¿Hay que instalar? Sí cuando falta el motor o cuando el instalado no es
    /// el paquete fijado. Con el override manual se respeta lo que ya haya.
    pub fn needs_install(&self) -> bool {
        if !self.installed() {
            return true;
        }
        if override_url().is_some() {
            return false;
        }
        match bundle_package() {
            Ok(p) => !self.has_package(&p.sha256),
            Err(_) => false,
        }
    }
    fn has_package(&self, sha256: &str) -> bool {
        self.installed_sha256().is_some_and(|s| s.eq_ignore_ascii_case(sha256))
    }
}

/// Archivo dentro de `pkg/` con el SHA-256 del paquete instalado.
const SHA_MARKER: &str = ".drakestar-package-sha256";

/// Upstream oficial, solo como respaldo del espejo: es un tag móvil, así que
/// en cuanto publiquen otro nightly el SHA-256 fijado lo rechazará.
const UPSTREAM: &str = "https://github.com/horizon-rust/horizon/releases/download/nightly";

fn override_url() -> Option<String> {
    std::env::var("DRAKESTAR_HORIZON_URL").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

// ---------- descarga ----------

/// Manifiesto de los paquetes de Horizon fijados (`horizon-bundle.json` en la
/// raíz del repo). Lo usan el runtime y el script de CI que los empaqueta en
/// los instaladores.
const BUNDLE_MANIFEST_JSON: &str = include_str!("../../../horizon-bundle.json");

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BundlePackage {
    /// Nombre del archivo dentro del release espejo y del paquete de Tauri.
    pub file: String,
    /// SHA-256 fijado (el que publica Horizon en su `SHA256SUMS`).
    pub sha256: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct BundleManifest {
    pub commit: String,
    pub nightly: String,
    pub mirror: String,
    pub packages: std::collections::BTreeMap<String, BundlePackage>,
}

/// Lee y valida `horizon-bundle.json` (embebido en el binario).
pub fn bundle_manifest() -> McResult<BundleManifest> {
    let manifest: BundleManifest = serde_json::from_str(BUNDLE_MANIFEST_JSON)
        .map_err(|e| McError::Invalid(format!("horizon-bundle.json ilegible: {e}")))?;
    if manifest.mirror.trim().is_empty() {
        return Err(McError::Invalid("horizon-bundle.json sin espejo".into()));
    }
    Ok(manifest)
}

/// Clave de plataforma usada en `horizon-bundle.json`.
pub fn platform_key() -> McResult<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("linux-x86_64"),
        ("windows", "x86_64") => Ok("windows-x86_64"),
        ("windows", "aarch64") => Ok("windows-aarch64"),
        ("macos", "aarch64") => Ok("macos-aarch64"),
        ("macos", "x86_64") => Ok("macos-x86_64"),
        (os, arch) => Err(McError::NotFound(format!("Horizon no publica paquete para {os}/{arch}"))),
    }
}

/// Paquete fijado para esta plataforma (archivo y SHA-256).
pub fn bundle_package() -> McResult<BundlePackage> {
    let manifest = bundle_manifest()?;
    let key = platform_key()?;
    let pkg = manifest
        .packages
        .get(key)
        .ok_or_else(|| McError::NotFound(format!("horizon-bundle.json no trae paquete para {key}")))?;
    if !drakestar_net::sha256_wellformed(&pkg.sha256) {
        return Err(McError::Invalid(format!("SHA-256 invalido para {key} en horizon-bundle.json")));
    }
    Ok(pkg.clone())
}

/// URL del paquete de binarios por plataforma, servida desde el espejo propio
/// fijado en `horizon-bundle.json` (no depende del nightly móvil de GitHub).
pub fn package_url() -> McResult<String> {
    let manifest = bundle_manifest()?;
    let pkg = bundle_package()?;
    Ok(format!("{}/{}", manifest.mirror.trim_end_matches('/'), pkg.file))
}

/// Nombre del archivo del paquete (el que aparece en su `SHA256SUMS`).
pub fn package_name(url: &str) -> &str {
    url.rsplit_once('/').map(|(_, n)| n).unwrap_or("horizon-package")
}

/// Resolve the Horizon package URL for the current platform, optionally overridden by a
/// custom base URL or direct archive URL (e.g. `DRAKESTAR_HORIZON_URL`).
pub fn package_url_with(override_url: Option<&str>) -> McResult<String> {
    let default = package_url()?;
    let Some(raw) = override_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    if raw.ends_with(".tar.gz") || raw.ends_with(".tgz") || raw.ends_with(".zip") {
        Ok(raw.to_string())
    } else {
        Ok(format!("{}/{}", raw.trim_end_matches('/'), package_name(&default)))
    }
}

/// Para overrides manuales (`DRAKESTAR_HORIZON_URL`) que apuntan a un espejo
/// con su propio `SHA256SUMS`: se baja ese archivo y se lee el hash del
/// paquete. El camino normal usa el SHA-256 fijado en `horizon-bundle.json`.
fn nightly_sha256(url: &str) -> McResult<String> {
    let sums_url = url.rsplit_once('/').map(|(base, _)| format!("{base}/SHA256SUMS")).ok_or_else(|| McError::Invalid("url de Horizon sin checksums".into()))?;
    let text = drakestar_net::fetch_text(&sums_url)?;
    let name = url.rsplit_once('/').map(|(_, n)| n).unwrap_or("");
    sha_in_sums(&text, name).ok_or_else(|| McError::NotFound(format!("SHA256SUMS de Horizon no trae {name}")))
}

/// Lee el hash de `name` dentro de un `SHA256SUMS` (`hash  archivo`, con el
/// `*` opcional de binario).
pub fn sha_in_sums(sums: &str, name: &str) -> Option<String> {
    for line in sums.lines() {
        let mut f = line.split_whitespace();
        if let (Some(hash), Some(file)) = (f.next(), f.next()) {
            if file.trim_start_matches('*') == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return Some(hash.to_string());
            }
        }
    }
    None
}

/// Instala el paquete de Horizon. Se extrae **completo** a `pkg/`: además de
/// los binarios trae `research-lock.json`, que `horizon-prepare` necesita
/// junto al programa (o vía `--root`, que es lo que le pasamos al preparar).
///
/// Primero busca el archivo empaquetado dentro del launcher (`bundle_dir`,
/// el `$RESOURCE/horizon` de Tauri) y lo verifica contra el SHA-256 fijado en
/// `horizon-bundle.json`. Si no está o está dañado, baja el paquete del espejo
/// propio y, si falla, del upstream, siempre con ese mismo hash. `DRAKESTAR_HORIZON_URL` sigue funcionando como override
/// manual (base o URL directa de un espejo que publique `SHA256SUMS`).
///
/// La extracción es en proceso (crates `tar`/`flate2`/`zip`), no con un `tar`
/// externo: en Windows el paquete es un `.zip` y no se puede asumir que exista
/// la herramienta. Todos los formatos se tratan igual: el archivo trae una
/// carpeta con el nombre de la plataforma y se extrae su contenido en la raíz
/// de `pkg/` (lo que `--root` después le pasa a preparar).
pub fn install(hz: &Hz) -> McResult<()> {
    install_with_bundle(hz, None)
}

pub fn install_with_bundle(hz: &Hz, bundle_dir: Option<&Path>) -> McResult<()> {
    if let Some(raw) = override_url() {
        let url = package_url_with(Some(&raw))?;
        return install_from(hz, &url);
    }

    let package = bundle_package()?;
    let expected_sha = package.sha256.to_ascii_lowercase();
    if let Some(dir) = bundle_dir {
        let archive = dir.join(&package.file);
        // un recurso dañado o alterado no se usa: se intenta la descarga
        if archive.is_file() && install_bundle_archive(hz, &archive, &expected_sha).is_ok() {
            return Ok(());
        }
    }

    let urls = [package_url()?, format!("{UPSTREAM}/{}", package.file)];
    install_pinned(hz, &urls, &package.file, &expected_sha)
}

/// Prueba las URL en orden e instala la primera que entregue el paquete con el
/// SHA-256 fijado. Si fallan todas, devuelve el error de la primera (el espejo).
fn install_pinned(hz: &Hz, urls: &[String], file: &str, sha256: &str) -> McResult<()> {
    std::fs::create_dir_all(&hz.shared)?;
    let tmp = hz.shared.join(file);
    let mut first_error = None;
    for url in urls {
        let _ = std::fs::remove_file(&tmp);
        match download_verified(url, &tmp, sha256, None, |_| {}) {
            Ok(_) => {
                let r = install_archive(hz, &tmp, sha256, true);
                let _ = std::fs::remove_file(&tmp);
                return r;
            }
            Err(e) => {
                first_error.get_or_insert(map_404(e.into(), url, hz));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(first_error.unwrap_or_else(|| McError::Invalid("Horizon sin origen de descarga".into())))
}

/// Verifica un archivo empaquetado contra el SHA-256 fijado y lo extrae. El
/// archivo dentro de los recursos del launcher no se borra.
fn install_bundle_archive(hz: &Hz, archive: &Path, expected_sha: &str) -> McResult<()> {
    let got = drakestar_net::sha256_file(archive)?;
    if got != expected_sha.to_ascii_lowercase() {
        return Err(McError::Invalid(format!(
            "el paquete de Horizon empaquetado no coincide con el SHA-256 fijado ({got} != {expected_sha})"
        )));
    }
    install_archive(hz, archive, expected_sha, false)
}

fn map_404(err: McError, url: &str, hz: &Hz) -> McError {
    match err {
        McError::Net(ref msg) if msg.contains("404") => McError::NotFound(format!(
            "Horizon devolvio 404 para {url}. Verifica tu conexion o configura DRAKESTAR_HORIZON_URL con un espejo verificado, \
             o coloca {CLIENT_BIN} y {PREPARE_BIN} en {}.",
            hz.pkg().display()
        )),
        other => other,
    }
}

/// Download, verify (`SHA256SUMS`), and extract a Horizon package from `url` into `hz.pkg()`.
pub fn install_from(hz: &Hz, url: &str) -> McResult<()> {
    let name = package_name(url);
    let sha = nightly_sha256(url).map_err(|e| map_404(e, url, hz))?;
    std::fs::create_dir_all(&hz.shared)?;
    let tmp = hz.shared.join(name);
    let _ = std::fs::remove_file(&tmp); // si quedo uno a medias de un intento fallido
    let _n = download_verified(url, &tmp, &sha, None, |_| {}).map_err(|e| map_404(e.into(), url, hz))?;
    let r = install_archive(hz, &tmp, &sha, true);
    let _ = std::fs::remove_file(&tmp);
    r
}

/// Extrae el archivo a `pkg/` de forma atómica (staging y rename). Si la
/// extracción falla y `remove_on_error` es true, borra el archivo (temporal
/// de red); el paquete empaquetado en los recursos del launcher no se toca.
/// El motor anterior solo se borra cuando el nuevo ya quedó en su sitio.
fn install_archive(hz: &Hz, archive: &Path, sha256: &str, remove_on_error: bool) -> McResult<()> {
    let staging = hz.shared.join("pkg.nueva");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let cleanup = |staging: &Path| {
        let _ = std::fs::remove_dir_all(staging);
        if remove_on_error {
            let _ = std::fs::remove_file(archive);
        }
    };
    if let Err(e) = extract_package(archive, &staging) {
        cleanup(&staging);
        return Err(e);
    }
    if let Err(e) = make_binaries_executable(&staging) {
        cleanup(&staging);
        return Err(e);
    }
    let client = staging.join(CLIENT_BIN);
    let prepare = staging.join(PREPARE_BIN);
    if !client.is_file() || !prepare.is_file() {
        cleanup(&staging);
        return Err(McError::NotFound("el paquete de Horizon no trae los binarios".into()));
    }
    if let Err(e) = std::fs::write(staging.join(SHA_MARKER), sha256) {
        cleanup(&staging);
        return Err(e.into());
    }
    let previous = hz.shared.join("pkg.anterior");
    let _ = std::fs::remove_dir_all(&previous);
    if hz.pkg().exists() {
        if let Err(e) = std::fs::rename(hz.pkg(), &previous) {
            cleanup(&staging);
            return Err(e.into());
        }
    }
    if let Err(e) = std::fs::rename(&staging, hz.pkg()) {
        let _ = std::fs::rename(&previous, hz.pkg());
        cleanup(&staging);
        return Err(e.into());
    }
    let _ = std::fs::remove_dir_all(&previous);
    Ok(())
}

/// Ruta dentro del paquete una vez quitada la carpeta de la plataforma. Se
/// descarta cualquier componente que no sea un nombre simple (`..`, absolutas,
/// prefijos de Windows): nada puede escapar del destino.
fn sanitized_rel(p: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let comps: Vec<_> = p.components().collect();
    // sin carpeta de plataforma, o con algo que no sea un nombre simple
    // (`..`, rutas absolutas, prefijos de Windows): se descarta
    if comps.len() < 2 || comps.iter().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let rest: PathBuf = comps[1..].iter().map(|c| c.as_os_str()).collect();
    Some(rest)
}

/// Extrae el paquete a `dest` quitando la carpeta raíz (la de la plataforma).
/// El formato se deduce del nombre: `.zip` (Windows/macOS) o `.tar.gz` (Linux).
pub fn extract_package(archive: &Path, dest: &Path) -> McResult<()> {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.ends_with(".zip") {
        extract_zip(archive, dest)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_targz(archive, dest)
    } else {
        Err(McError::Invalid(format!("paquete de Horizon con formato desconocido: {name}")))
    }
}

fn extract_zip(archive: &Path, out: &Path) -> McResult<()> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
    for i in 0..z.len() {
        let mut f = z.by_index(i)?;
        // `enclosed_name` ya rechaza rutas que se salen del destino
        let Some(rel) = f.enclosed_name().and_then(|p| sanitized_rel(&p)) else { continue };
        let dest = out.join(rel);
        if f.is_dir() {
            std::fs::create_dir_all(&dest)?;
        } else {
            if let Some(p) = dest.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut o = std::fs::File::create(&dest)?;
            std::io::copy(&mut f, &mut o)?;
        }
    }
    Ok(())
}

fn extract_targz(archive: &Path, out: &Path) -> McResult<()> {
    let gz = flate2::read::GzDecoder::new(std::fs::File::open(archive)?);
    let mut t = tar::Archive::new(gz);
    t.set_preserve_permissions(true);
    for entry in t.entries().map_err(|e| McError::Io(std::io::Error::other(e.to_string())))? {
        let mut e = entry.map_err(|e| McError::Io(std::io::Error::other(e.to_string())))?;
        let Some(rel) = sanitized_rel(&e.path().map_err(|e| McError::Io(e))?) else { continue };
        // los paquetes solo traen archivos y carpetas: un enlace podría
        // redirigir la escritura de una entrada posterior fuera del destino
        let kind = e.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(McError::Invalid(format!("el paquete de Horizon trae una entrada no permitida: {}", rel.display())));
        }
        // `unpack` crea directorios, escribe el archivo y (con
        // `preserve_permissions`) deja el modo tal como viene en el tar
        e.unpack(out.join(rel)).map_err(|e| McError::Io(e))?;
    }
    Ok(())
}

/// El `.zip` de Windows/macOS no guarda permisos: se marcan ejecutables los
/// binarios del motor (en Windows no hace falta, es un no-op).
#[cfg(unix)]
fn make_binaries_executable(pkg: &Path) -> McResult<()> {
    use std::os::unix::fs::PermissionsExt;
    for b in [CLIENT_BIN, PREPARE_BIN] {
        let p = pkg.join(b);
        if p.is_file() {
            let mut perms = std::fs::metadata(&p)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms)?;
        }
    }
    Ok(())
}
#[cfg(not(unix))]
fn make_binaries_executable(_pkg: &Path) -> McResult<()> {
    Ok(())
}

// ---------- insumos (lo que lee horizon-prepare) ----------

/// Los archivos que `horizon-prepare` lee en modo launcher de terceros.
pub struct Inputs {
    pub version_json: PathBuf,
    pub client_jar: PathBuf,
    pub libraries_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub server_jar: PathBuf,
}

/// Los pins que Horizon publica junto a sus binarios (`research-lock.json`):
/// qué build de cada archivo del juego acepta su preparador.
pub struct Lock {
    /// SHA-1 de los JSON de versión que acepta (Mojang republiega la 26.3).
    pub accepted_manifest: Vec<String>,
    /// El fijado, para bajarlo cuando el nuestro no está en la lista.
    pub manifest_sha1: Option<String>,
    pub client_sha1: Option<String>,
    pub server_sha1: Option<String>,
    pub java_major: u32,
}

/// Lee el lock del paquete instalado. Sin lock no se puede preparar: es lo que
/// le dice a Horizon que nuestros archivos son los que él espera.
pub fn read_lock(hz: &Hz) -> McResult<Lock> {
    let path = hz.pkg().join("research-lock.json");
    let text = std::fs::read_to_string(&path).map_err(|_| McError::NotFound("el paquete de Horizon no trae research-lock.json".into()))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| McError::Invalid(format!("research-lock.json ilegible: {e}")))?;
    let m = v.get("minecraft").ok_or_else(|| McError::Invalid("research-lock.json sin seccion minecraft".into()))?;
    let list = |key: &str| -> Vec<String> {
        m.get(key)
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };
    Ok(Lock {
        accepted_manifest: list("accepted_manifest_sha1"),
        manifest_sha1: m.get("manifest_sha1").and_then(|s| s.as_str()).map(String::from),
        client_sha1: m.get("client_sha1").and_then(|s| s.as_str()).map(String::from),
        server_sha1: m.get("server_sha1").and_then(|s| s.as_str()).map(String::from),
        java_major: m.get("java_major").and_then(|n| n.as_u64()).unwrap_or(PREPARE_JAVA as u64) as u32,
    })
}

fn sha1_of(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(&bytes);
    Some(bytes_to_hex(h.finalize().as_slice()))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Deja en `dirs` un JSON de versión que Horizon acepta. Mojang republiega la
/// 26.3 (cambia solo el assetIndex): si el que tenemos no está en su lista, se
/// baja el que ellos fijan por su SHA-1.
pub fn ensure_pinned_manifest(hz: &Hz, d: &Dirs, mc: &str, sink: &dyn ProgressSink) -> McResult<()> {
    let lock = read_lock(hz)?;
    let path = d.version_json(mc);
    if let Some(h) = sha1_of(&path) {
        if lock.accepted_manifest.contains(&h) || lock.manifest_sha1.as_deref() == Some(h.as_str()) {
            return Ok(());
        }
    }
    let sha = lock.manifest_sha1.ok_or_else(|| McError::NotFound("Horizon no fija un manifest para esa version".into()))?;
    sink.stage("minecraft", &format!("Bajando la build de {mc} que Horizon acepta"));
    // el hash del paquete de piston ES el sha1 de su contenido
    let url = format!("https://piston-meta.mojang.com/v1/packages/{sha}/{mc}.json");
    download_verified(&url, &path, &sha, None, |_| {})?;
    Ok(())
}

/// Resuelve los insumos: deja el JSON de versión que Horizon acepta, instala la
/// vanilla `mc` (jar, librerías y assets compartidos, idempotente) y baja el
/// server jar, que Horizon pide y que el camino Java no usa.
pub fn ensure_inputs(hz: &Hz, d: &Dirs, mc: &str, sink: &dyn ProgressSink) -> McResult<Inputs> {
    ensure_pinned_manifest(hz, d, mc, sink)?;
    crate::install::install(d, mc, sink)?;
    let vjson_path = d.version_json(mc);
    let v: VersionJson =
        serde_json::from_str(&std::fs::read_to_string(&vjson_path)?).map_err(|e| McError::Invalid(format!("version JSON ilegible: {e}")))?;
    let server_jar = d.version_dir(mc).join("server.jar");
    match v.downloads.as_ref().and_then(|d| d.server.as_ref()) {
        Some(f) if !f.url.is_empty() => {
            download_verified(&f.url, &server_jar, &f.sha1, Some(f.size), |_| {})?;
        }
        _ => return Err(McError::NotFound(format!("la version {mc} no trae server jar"))),
    }
    Ok(Inputs {
        version_json: vjson_path,
        client_jar: d.version_jar(mc),
        libraries_dir: d.libraries(),
        assets_dir: d.assets(),
        server_jar,
    })
}

/// El JDK que pide la preparación (no el JRE del juego).
pub fn prepare_java(d: &Dirs, sink: &dyn ProgressSink) -> McResult<PathBuf> {
    let exe = crate::java::ensure_jdk(d, PREPARE_JAVA, sink)?;
    // ensure_jdk devuelve `.../bin/java(.exe)`, pero horizon-prepare espera JAVA_HOME
    Ok(exe
        .parent()
        .and_then(|bin| bin.parent())
        .map(Path::to_path_buf)
        .unwrap_or(exe))
}

/// Args de `horizon-prepare` (`--complete`: recursos + sonidos, falla si algo
/// falta; es idempotente gracias a su `--check` interno). `--root` apunta a
/// la carpeta del paquete, donde vive el `research-lock.json` con los pins.
pub fn prepare_args(hz: &Hz, inputs: &Inputs, java_home: &Path) -> Vec<String> {
    let mut a = vec![
        "--prepare".to_string(),
        "--complete".to_string(),
        "--root".to_string(),
        hz.pkg().to_string_lossy().into_owned(),
        "--version-json".to_string(),
        inputs.version_json.to_string_lossy().into_owned(),
        "--client-jar".to_string(),
        inputs.client_jar.to_string_lossy().into_owned(),
        "--libraries-dir".to_string(),
        inputs.libraries_dir.to_string_lossy().into_owned(),
        "--assets-dir".to_string(),
        inputs.assets_dir.to_string_lossy().into_owned(),
        "--server-jar".to_string(),
        inputs.server_jar.to_string_lossy().into_owned(),
        "--java-home".to_string(),
        java_home.to_string_lossy().into_owned(),
        "--output".to_string(),
        hz.resources().to_string_lossy().into_owned(),
    ];
    a.shrink_to_fit();
    a
}

/// Corre la preparación. Devuelve error si Horizon informa que falta algo.
pub fn prepare(hz: &Hz, inputs: &Inputs, java_home: &Path) -> McResult<()> {
    let args = prepare_args(hz, inputs, java_home);
    let st = std::process::Command::new(hz.prepare())
        .args(&args)
        .output()
        .map_err(|e| McError::Io(e))?;
    if !st.status.success() {
        let msg = String::from_utf8_lossy(&st.stderr);
        return Err(McError::Io(std::io::Error::other(format!(
            "horizon-prepare falló: {}",
            msg.lines().last().unwrap_or("").trim()
        ))));
    }
    Ok(())
}

// ---------- lanzamiento ----------

/// Plan de lanzamiento del cliente nativo.
///
/// `server` es `host[:puerto]` (modo online, adaptador experimental) y
/// `session` el archivo con la sesión de la cuenta de Microsoft que produce
/// nuestro login (`drakestar-rust-client --login` + el puente de sesión).
pub fn launch_plan(hz: &Hz, server: Option<&str>, session: Option<&Path>, render_distance: u32) -> Plan {
    let mut args = vec![
        "--resources".to_string(),
        hz.resources().to_string_lossy().into_owned(),
        // la carpeta de juego (mods, saves, opciones) vive en la instancia,
        // como en el modo Java; sin `--game-dir` el motor usarÃ­a el directorio
        // desde el que se lanza
        "--game-dir".to_string(),
        hz.game.to_string_lossy().into_owned(),
        "--home".to_string(),
        hz.home.to_string_lossy().into_owned(),
        "--render-distance".to_string(),
        render_distance.clamp(2, 128).to_string(),
    ];
    let mut envs = std::collections::BTreeMap::new();
    // X11 para que el renombrado de ventana funcione (Linux); en Wayland puro
    // el título se queda como está (no hay forma desde fuera). En Windows y
    // macOS esa variable no existe: el título no se toca.
    #[cfg(unix)]
    envs.insert("WINIT_UNIX_BACKEND".to_string(), "x11".to_string());
    envs.insert("HORIZON_HOME".to_string(), hz.home.to_string_lossy().into_owned());
    if let Some(s) = server {
        args.push("--server".to_string());
        args.push(s.to_string());
        envs.insert("HORIZON_OLDER_SERVERS".to_string(), "1".to_string());
        if let Some(f) = session {
            args.push("--session-file".to_string());
            args.push(f.to_string_lossy().into_owned());
        }
    }
    Plan {
        program: hz.client(),
        args,
        cwd: hz.home.clone(),
        envs,
    }
}

// ---------- título de ventana ----------

/// Saca el id de ventana de un pid de la salida de `wmctrl -lp`
/// (`0x02400007  0 1234  host  Título`).
pub fn parse_wmctrl_window(out: &str, pid: u32) -> Option<String> {
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() >= 4 && f[2].parse::<u32>().ok() == Some(pid) {
            return Some(f[0].to_string());
        }
    }
    None
}

/// Ventana por título (el juego arranca como "Horizon"): el pid que tenemos no
/// siempre es el de la ventana —el proceso se bifurca—, pero el título sí.
pub fn parse_wmctrl_by_title(out: &str, title: &str) -> Option<String> {
    let want = title.to_lowercase();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() >= 5 {
            // f[0]=ventana, f[1]=escritorio, f[2]=pid, f[3]=host, f[4..]=título
            let name = f[4..].join(" ").to_lowercase();
            if name == want || name.starts_with(&format!("{want} ")) {
                return Some(f[0].to_string());
            }
        }
    }
    None
}

/// Renombra la ventana del juego. Best-effort: si el compositor es Wayland
/// puro, wmctrl no ve la ventana y se deja el título original.
///
/// Solo existe el camino de X11 (wmctrl): en Windows y macOS no hay forma de
/// renombrar una ventana ajena desde fuera, así que ahí no se hace nada.
#[cfg(unix)]
pub fn retitle(pid: u32, title: &str, rounds: usize, interval: Duration) -> bool {
    let mut renamed = false;
    for _ in 0..rounds.max(1) {
        if let Ok(out) = std::process::Command::new("wmctrl").arg("-lp").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            let wid = parse_wmctrl_window(&text, pid).or_else(|| parse_wmctrl_by_title(&text, "Horizon"));
            if let Some(wid) = wid {
                let _ = std::process::Command::new("wmctrl")
                    .args(["-i", "-r", &wid, "-T", title])
                    .status();
                renamed = true;
            }
        }
        std::thread::sleep(interval);
    }
    renamed
}

/// En Windows y macOS no hay wmctrl: el título se queda como está.
#[cfg(not(unix))]
pub fn retitle(_pid: u32, _title: &str, _rounds: usize, _interval: Duration) -> bool {
    false
}

/// Renombra la ventana en cuanto aparece, sin bloquear el arranque
/// (best-effort; en Windows/macOS no hace nada).
pub fn spawn_retitle(pid: u32) {
    let _ = pid;
    #[cfg(unix)]
    {
        let title = WINDOW_TITLE.to_string();
        std::thread::spawn(move || {
            retitle(pid, &title, 40, Duration::from_millis(250));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hz() -> Hz {
        Hz { shared: PathBuf::from("/data/horizon"), home: PathBuf::from("/data/instances/x/horizon-home"), game: PathBuf::from("/data/instances/x") }
    }
    fn inputs() -> Inputs {
        Inputs {
            version_json: PathBuf::from("/data/versions/26.3/26.3.json"),
            client_jar: PathBuf::from("/data/versions/26.3/26.3.jar"),
            libraries_dir: PathBuf::from("/data/libraries"),
            assets_dir: PathBuf::from("/data/assets"),
            server_jar: PathBuf::from("/data/versions/26.3/server.jar"),
        }
    }

    #[test]
    fn prepare_usa_archivos_nombrados_y_complete() {
        let a = prepare_args(&hz(), &inputs(), Path::new("/opt/jdk25"));
        // en Windows las rutas construidas llevan `\`: se normaliza para que la
        // prueba valga igual en todos los sistemas
        let j = a.join(" ").replace('\\', "/");
        assert!(j.contains("--prepare --complete"), "debe ser idempotente y completo: {j}");
        for f in [
            "--root /data/horizon/pkg",
            "--version-json /data/versions/26.3/26.3.json",
            "--client-jar",
            "--libraries-dir /data/libraries",
            "--assets-dir /data/assets",
            "--server-jar",
            "--java-home /opt/jdk25",
            "--output /data/horizon/resources/26.3",
        ] {
            assert!(j.contains(f), "falta {f} en {j}");
        }
    }

    #[test]
    fn plan_singleplayer_sin_servidor() {
        let p = launch_plan(&hz(), None, None, DEFAULT_RENDER_DISTANCE);
        let j = p.args.join(" ").replace('\\', "/");
        assert!(j.contains(&format!("--resources /data/horizon/resources/{MC_NATIVE}")));
        assert!(j.contains("--render-distance 8"));
        assert!(!j.contains("--server"));
        assert!(!j.contains("--session-file"));
        // X11 solo en Linux: es para poder renombrar la ventana con wmctrl
        #[cfg(unix)]
        assert_eq!(p.envs.get("WINIT_UNIX_BACKEND").map(String::as_str), Some("x11"));
        #[cfg(not(unix))]
        assert!(!p.envs.contains_key("WINIT_UNIX_BACKEND"));
        assert_eq!(p.envs.get("HORIZON_HOME").map(String::as_str), Some(hz().home.to_string_lossy().as_ref()));
    }

    #[test]
    fn plan_servidor_enciende_adaptador_y_sesion() {
        let p = launch_plan(&hz(), Some("mc.drakescraft.cl:25565"), Some(Path::new("/inst/sesion.json")), 12);
        let j = p.args.join(" ");
        assert!(j.contains("--server mc.drakescraft.cl:25565 --session-file /inst/sesion.json"));
        assert_eq!(p.envs.get("HORIZON_OLDER_SERVERS").map(String::as_str), Some("1"), "26.2 va por el adaptador experimental");
    }

    #[test]
    fn distancia_de_render_se_acota() {
        let cerca = launch_plan(&hz(), None, None, 1).args.join(" ");
        assert!(cerca.contains("--render-distance 2"), "{cerca}");
        let lejos = launch_plan(&hz(), None, None, 900).args.join(" ");
        assert!(lejos.contains("--render-distance 128"), "{lejos}");
    }

    #[test]
    fn wmctrl_por_titulo() {
        let out = "0x02400007  0 1234 host Horizon\n0x02c00002  0 999 otro DrakeStar\n";
        assert_eq!(parse_wmctrl_by_title(out, "Horizon").as_deref(), Some("0x02400007"));
        assert_eq!(parse_wmctrl_by_title(out, "DrakeStar 26.3").as_deref(), None);
    }

    #[test]
    fn wmctrl_por_pid() {
        let out = "0x02400007  0 1234 host Horizon\n0x02c00002  0 999 otro DrakeStar\n";
        assert_eq!(parse_wmctrl_window(out, 1234).as_deref(), Some("0x02400007"));
        assert_eq!(parse_wmctrl_window(out, 7), None);
        assert_eq!(parse_wmctrl_window("basura", 1), None);
    }

    #[test]
    fn lock_del_paquete_se_lee() {
        let dir = std::env::temp_dir().join(format!("hz-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pkg = dir.join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("research-lock.json"),
            r#"{"minecraft":{"version":"26.3","manifest_sha1":"11f1aaa","accepted_manifest_sha1":["969fbbb","4fe1ccc"],"client_sha1":"e877","server_sha1":"3368","java_major":25}}"#,
        )
        .unwrap();
        let hz = Hz { shared: dir.clone(), home: dir.join("home"), game: dir.join("game") };
        let lock = read_lock(&hz).unwrap();
        assert_eq!(lock.java_major, 25);
        assert_eq!(lock.manifest_sha1.as_deref(), Some("11f1aaa"));
        assert_eq!(lock.accepted_manifest.len(), 2);
        assert!(lock.accepted_manifest.contains(&"4fe1ccc".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_que_horizon_acepta_no_se_vuelve_a_bajar() {
        let dir = std::env::temp_dir().join(format!("hz-man-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pkg = dir.join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        let d = crate::Dirs::new(dir.join("data"));
        std::fs::create_dir_all(d.version_dir("26.3")).unwrap();
        let json = d.version_json("26.3");
        std::fs::write(&json, br#"{"id":"26.3"}"#).unwrap();
        let h = sha1_of(&json).unwrap();
        std::fs::write(
            pkg.join("research-lock.json"),
            format!(r#"{{"minecraft":{{"accepted_manifest_sha1":["{h}"]}}}}"#),
        )
        .unwrap();
        let hz = Hz { shared: dir.clone(), home: dir.join("home"), game: dir.join("game") };
        // está en la lista: no hace falta red y no toca el archivo
        assert!(ensure_pinned_manifest(&hz, &d, "26.3", &crate::NullSink).is_ok());
        assert_eq!(std::fs::read(&json).unwrap(), br#"{"id":"26.3"}"#);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha_del_nightly_se_lee_de_sus_sums() {
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  horizon-server-linux-x86_64.tar.gz\n\
                    83d36c5a2f8b6690d4d77411dfc3f85753319184fffe738ee5f0a4c552a0eabe  horizon-linux-x86_64.tar.gz\n";
        assert_eq!(sha_in_sums(sums, "horizon-linux-x86_64.tar.gz").as_deref(), Some("83d36c5a2f8b6690d4d77411dfc3f85753319184fffe738ee5f0a4c552a0eabe"));
        assert_eq!(sha_in_sums(sums, "no-existe.tar.gz"), None);
        assert_eq!(sha_in_sums("basura", "horizon-linux-x86_64.tar.gz"), None);
    }

    /// El paquete se resuelve por plataforma desde el espejo propio fijado en
    /// `horizon-bundle.json`: Windows (x64 y arm64), Linux x86_64 y macOS
    /// (arm64 y x64).
    #[test]
    fn url_del_paquete_es_la_de_la_plataforma() {
        let manifest = bundle_manifest().expect("horizon-bundle.json valido");
        if platform_key().is_err() {
            return; // plataforma sin paquete publicado: no hay nada que comparar
        }
        let package = bundle_package().expect("esta plataforma tiene paquete de Horizon");
        let url = package_url().expect("esta plataforma tiene paquete de Horizon");
        assert!(
            url.starts_with(&format!("{}/", manifest.mirror.trim_end_matches('/'))),
            "la URL tiene que salir del espejo fijado: {url}"
        );
        assert_eq!(package_name(&url), package.file);
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let esperado = match (os, arch) {
            ("linux", "x86_64") => "horizon-linux-x86_64.tar.gz",
            ("windows", "x86_64") => "horizon-windows-x64.zip",
            ("windows", "aarch64") => "horizon-windows-arm64.zip",
            ("macos", "aarch64") => "horizon-macos-arm64.zip",
            ("macos", "x86_64") => "horizon-macos-x64.zip",
            _ => return, // sin paquete publicado: no hay nada que comparar
        };
        assert_eq!(package.file, esperado, "URL inesperada para {os}/{arch}");
    }

    #[test]
    fn bundle_manifest_fija_todas_las_plataformas() {
        let manifest = bundle_manifest().unwrap();
        assert_eq!(manifest.commit.len(), 40, "commit: {}", manifest.commit);
        assert!(!manifest.nightly.is_empty());
        for key in ["linux-x86_64", "windows-x86_64", "windows-aarch64", "macos-aarch64", "macos-x86_64"] {
            let p = manifest.packages.get(key).unwrap_or_else(|| panic!("falta {key} en horizon-bundle.json"));
            assert!(drakestar_net::sha256_wellformed(&p.sha256), "SHA-256 invalido en {key}: {}", p.sha256);
            assert!(!p.file.is_empty(), "archivo vacio en {key}");
        }
    }

    #[test]
    fn install_bundle_archive_verifica_sha_y_extrae_sin_borrar_el_paquete() {
        let dir = std::env::temp_dir().join(format!("hz-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = bundle_package().unwrap().file;
        let archive = dir.join(&name);
        if name.ends_with(".zip") {
            zip_de_prueba(&archive);
        } else {
            targz_de_prueba(&archive);
        }
        let sha = drakestar_net::sha256_file(&archive).unwrap();
        let hz = Hz { shared: dir.join("shared"), home: dir.join("home"), game: dir.join("game") };

        // un hash que no coincide no extrae ni deja `pkg/` a medias
        let malo = "0".repeat(64);
        let err = install_bundle_archive(&hz, &archive, &malo).unwrap_err();
        assert!(matches!(err, McError::Invalid(_)), "esperaba Invalid, fue {err:?}");
        assert!(!hz.installed());
        assert!(archive.is_file(), "el archivo empaquetado no se borra");

        // con el hash correcto se extrae y los binarios quedan instalados
        install_bundle_archive(&hz, &archive, &sha).unwrap();
        assert!(hz.installed());
        assert_eq!(std::fs::read(hz.client()).unwrap(), b"cliente");
        assert_eq!(std::fs::read(hz.prepare()).unwrap(), b"preparar");
        assert!(archive.is_file(), "el archivo empaquetado sigue en recursos");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un motor sin marca (launcher anterior) o de otro paquete se reinstala;
    /// el que ya coincide con el fijado, no.
    #[test]
    fn el_motor_instalado_se_compara_con_el_paquete_fijado() {
        let dir = std::env::temp_dir().join(format!("hz-marca-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let hz = Hz { shared: dir.clone(), home: dir.join("home"), game: dir.join("game") };
        assert!(hz.needs_install(), "sin motor hay que instalar");
        std::fs::create_dir_all(hz.pkg()).unwrap();
        std::fs::write(hz.client(), b"viejo").unwrap();
        std::fs::write(hz.prepare(), b"viejo").unwrap();
        let fijado = bundle_package().unwrap().sha256;
        assert!(hz.installed() && hz.needs_install(), "sin marca se reinstala");
        std::fs::write(hz.pkg().join(SHA_MARKER), "0".repeat(64)).unwrap();
        assert!(hz.needs_install(), "otro paquete se reinstala");
        std::fs::write(hz.pkg().join(SHA_MARKER), fijado).unwrap();
        assert!(!hz.needs_install());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Si el primer origen entrega algo distinto se rechaza y se usa el
    /// siguiente; si ninguno sirve, el motor anterior queda intacto.
    #[test]
    fn install_pinned_rechaza_un_origen_alterado_y_conserva_el_motor_anterior() {
        let dir = std::env::temp_dir().join(format!("hz-origen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("horizon-linux-x86_64.tar.gz");
        targz_de_prueba(&archive);
        let sha = drakestar_net::sha256_file(&archive).unwrap();
        let good = std::fs::read(&archive).unwrap();
        let hz = Hz { shared: dir.join("shared"), home: dir.join("home"), game: dir.join("game") };
        std::fs::create_dir_all(hz.pkg()).unwrap();
        std::fs::write(hz.client(), b"viejo").unwrap();
        std::fs::write(hz.prepare(), b"viejo").unwrap();

        let (port, handle) = spawn_mock_http(vec![("/malo.tar.gz", b"alterado".to_vec())]);
        let malo = format!("http://127.0.0.1:{port}/malo.tar.gz");
        assert!(install_pinned(&hz, &[malo], "p.tar.gz", &sha).is_err());
        let _ = handle.join();
        assert_eq!(std::fs::read(hz.client()).unwrap(), b"viejo");

        let (port, handle) = spawn_mock_http(vec![("/malo.tar.gz", b"alterado".to_vec()), ("/bueno.tar.gz", good)]);
        let urls = [format!("http://127.0.0.1:{port}/malo.tar.gz"), format!("http://127.0.0.1:{port}/bueno.tar.gz")];
        install_pinned(&hz, &urls, "p.tar.gz", &sha).unwrap();
        let _ = handle.join();
        assert_eq!(std::fs::read(hz.client()).unwrap(), b"cliente");
        assert!(hz.has_package(&sha));
        assert!(!hz.shared.join("pkg.anterior").exists() && !hz.shared.join("p.tar.gz").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn el_tar_con_enlaces_se_rechaza() {
        let dir = std::env::temp_dir().join(format!("hz-enlace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("out")).unwrap();
        let path = dir.join("p.tar.gz");
        let enc = flate2::write::GzEncoder::new(std::fs::File::create(&path).unwrap(), flate2::Compression::default());
        let mut b = tar::Builder::new(enc);
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, "horizon-linux-x86_64/nested", "../../fuera").unwrap();
        b.into_inner().unwrap().finish().unwrap();
        assert!(matches!(extract_package(&path, &dir.join("out")), Err(McError::Invalid(_))));
        assert!(std::fs::symlink_metadata(dir.join("out/nested")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn zip_de_prueba(path: &Path) {
        use std::io::Write;
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts: zip::write::SimpleFileOptions = Default::default();
        z.start_file("horizon-windows-x64/", opts).unwrap(); // entrada de directorio
        z.start_file(format!("horizon-windows-x64/{CLIENT_BIN}"), opts).unwrap();
        z.write_all(b"cliente").unwrap();
        z.start_file(format!("horizon-windows-x64/{PREPARE_BIN}"), opts).unwrap();
        z.write_all(b"preparar").unwrap();
        z.start_file("horizon-windows-x64/research-lock.json", opts).unwrap();
        z.write_all(b"{}").unwrap();
        z.start_file("horizon-windows-x64/nested/data.bin", opts).unwrap();
        z.write_all(b"datos").unwrap();
        z.start_file("../../escapado.txt", opts).unwrap(); // no puede salir del destino
        z.write_all(b"fuera").unwrap();
        z.finish().unwrap();
    }

    fn targz_de_prueba(path: &Path) {
        use std::io::Write;
        let f = std::fs::File::create(path).unwrap();
        let enc = flate2::write::GzEncoder::new(f, flate2::Compression::default());
        let mut b = tar::Builder::new(enc);
        for (n, c) in [(CLIENT_BIN, b"cliente" as &[u8]), (PREPARE_BIN, b"preparar")] {
            let mut h = tar::Header::new_gnu();
            h.set_size(c.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, format!("horizon-linux-x86_64/{n}"), c).unwrap();
        }
        let mut enc = b.into_inner().unwrap();
        enc.flush().unwrap();
        enc.finish().unwrap();
    }

    /// Los dos formatos que publica Horizon (`.zip` de Windows/macOS y
    /// `.tar.gz` de Linux) se extraen igual: sin la carpeta de la plataforma.
    /// La entrada con `..` del `.zip` (que sí se puede escribir) se descarta:
    /// nada puede salir del destino (el `..` del tar lo cubre la prueba de
    /// `sanitized_rel`).
    #[test]
    fn extrae_zip_y_targz_sin_la_carpeta_de_plataforma() {
        let dir = std::env::temp_dir().join(format!("hz-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let zpath = dir.join("horizon-windows-x64.zip");
        zip_de_prueba(&zpath);
        let zout = dir.join("zip-out");
        std::fs::create_dir_all(&zout).unwrap();
        extract_package(&zpath, &zout).unwrap();
        assert_eq!(std::fs::read(zout.join(CLIENT_BIN)).unwrap(), b"cliente");
        assert_eq!(std::fs::read(zout.join("nested/data.bin")).unwrap(), b"datos");
        assert!(zout.join("research-lock.json").is_file());
        assert!(!zout.join("escapado.txt").exists() && !dir.join("escapado.txt").exists());

        let tpath = dir.join("horizon-linux-x86_64.tar.gz");
        targz_de_prueba(&tpath);
        let tout = dir.join("tar-out");
        std::fs::create_dir_all(&tout).unwrap();
        extract_package(&tpath, &tout).unwrap();
        assert_eq!(std::fs::read(tout.join(CLIENT_BIN)).unwrap(), b"cliente");
        assert_eq!(std::fs::read(tout.join(PREPARE_BIN)).unwrap(), b"preparar");
        assert!(!tout.join("escapado.txt").exists() && !dir.join("escapado.txt").exists());

        // del zip no salen permisos: los binarios se marcan ejecutables
        make_binaries_executable(&zout).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(zout.join(CLIENT_BIN)).unwrap().permissions().mode();
            assert!(mode & 0o111 != 0, "el cliente tiene que quedar ejecutable: {mode:o}");
        }

        // un formato que no es el de Horizon se rechaza, no se inventa
        let raro = dir.join("paquete.rar");
        std::fs::write(&raro, b"").unwrap();
        assert!(extract_package(&raro, &dir.join("otro")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// La ruta dentro del paquete se sanea: nada de `..`, ni rutas absolutas.
    #[test]
    fn sanitized_rel_quita_la_carpeta_raiz_y_rechaza_escapadas() {
        assert_eq!(sanitized_rel(Path::new("horizon-windows-x64/horizon-client.exe")), Some(PathBuf::from("horizon-client.exe")));
        assert_eq!(sanitized_rel(Path::new("horizon-linux-x86_64/nested/data.bin")), Some(PathBuf::from("nested/data.bin")));
        assert_eq!(sanitized_rel(Path::new("horizon-linux-x86_64/")), None);
        assert_eq!(sanitized_rel(Path::new("../escapado")), None);
        assert_eq!(sanitized_rel(Path::new("horizon-linux-x86_64/../escapado")), None);
        assert_eq!(sanitized_rel(Path::new("/etc/passwd")), None);
        assert_eq!(sanitized_rel(Path::new("")), None);
    }

    #[test]
    fn package_url_with_supports_base_and_full_overrides() {
        let default = package_url_with(None).unwrap();
        assert_eq!(default, package_url().unwrap());
        let name = package_name(&default);
        assert_eq!(
            package_url_with(Some("https://mirror.example.com/horizon/")).unwrap(),
            format!("https://mirror.example.com/horizon/{name}")
        );
        assert_eq!(
            package_url_with(Some("https://mirror.example.com/custom.tar.gz")).unwrap(),
            "https://mirror.example.com/custom.tar.gz"
        );
    }

    fn spawn_mock_http(routes: Vec<(&'static str, Vec<u8>)>) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for _ in 0..routes.len() {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let first_line = std::str::from_utf8(&req[..n]).unwrap_or("").lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                if let Some((_, body)) = routes.iter().find(|(p, _)| *p == path) {
                    let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        });
        (port, handle)
    }

    #[test]
    fn install_from_404_returns_clear_not_found_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("hz-404-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let hz = Hz { shared: dir.join("shared"), home: dir.join("home"), game: dir.join("game") };
        let (port, handle) = spawn_mock_http(vec![("/missing", vec![])]);
        let url = format!("http://127.0.0.1:{port}/horizon-linux-x86_64.tar.gz");
        let err = install_from(&hz, &url).unwrap_err();
        let _ = handle.join();
        match err {
            McError::NotFound(msg) => {
                assert!(msg.contains("404"), "unexpected message: {msg}");
                assert!(msg.contains("DRAKESTAR_HORIZON_URL"), "unexpected message: {msg}");
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
        assert!(!hz.installed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_from_mock_server_verifies_sha256_and_extracts() {
        let dir = std::env::temp_dir().join(format!("hz-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tpath = dir.join("horizon-linux-x86_64.tar.gz");
        targz_de_prueba(&tpath);
        let sha = drakestar_net::sha256_file(&tpath).unwrap();
        let archive_bytes = std::fs::read(&tpath).unwrap();
        let sums_bytes = format!("{sha}  horizon-linux-x86_64.tar.gz\n").into_bytes();

        let hz = Hz { shared: dir.join("shared"), home: dir.join("home"), game: dir.join("game") };
        let (port, handle) = spawn_mock_http(vec![
            ("/SHA256SUMS", sums_bytes),
            ("/horizon-linux-x86_64.tar.gz", archive_bytes),
        ]);
        let url = format!("http://127.0.0.1:{port}/horizon-linux-x86_64.tar.gz");
        install_from(&hz, &url).unwrap();
        let _ = handle.join();
        assert!(hz.installed());
        assert_eq!(std::fs::read(hz.client()).unwrap(), b"cliente");
        assert_eq!(std::fs::read(hz.prepare()).unwrap(), b"preparar");
        let _ = std::fs::remove_dir_all(&dir);
    }
}