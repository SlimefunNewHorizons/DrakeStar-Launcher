# DrakeStar — versión con mods en Rust (pruebas)

Copia del launcher original (`Testing Zone/Drakes - Launcher`, rama `main`) en la rama `rust-mods`.
El original no se tocó. `git log main..rust-mods` y `git diff main` muestran cada cambio.

## Qué hace

Agrega la opción **"Mods en Rust (prueba)"** a las instancias Fabric con servidor local de Minecraft 26.x.
Con la opción activada, al pulsar JUGAR el launcher:

1. Usa el DrakesPurpur modificado (con el cargador de mods Rust) de `<datos>/rust-mods/drakespurpur-rust-mods.jar`
   en lugar de bajar la release oficial de DrakesPurpur.
2. Copia los mods (`.dll`, `.so`, `.dylib`) de `<datos>/rust-mods/` a `server/mods/` de la instancia.
3. Prepara el cliente (Fabric 26.2 y Fabric API los instala como en cualquier instancia Fabric):
   - copia `drakes-rust-loader-*.jar` de `rust-mods/` a `mods/` de la instancia (y borra versiones viejas);
   - copia los mismos mods Rust a `<instancia>/rustmods/`, de donde los lee el Drakes Rust Loader.
   Si falta el jar del loader, avisa: el servidor rechaza a los clientes sin los mismos mods (huella distinta).
4. Arranca el servidor local y entra solo.

Si quitas un mod de `rust-mods/`, también desaparece del servidor y del cliente; los demás archivos de `mods/`
(Fabric API, mods de rendimiento) no se tocan.

Hay un preset, **"Create en Rust (solitario)"** (26.2, Fabric, puerto 25571), que ya trae la opción activada.

`<datos>` es la carpeta de datos de esta build: `%APPDATA%\net.drakes.drakestar.rustmods` en Windows.

## Cambios

| Archivo | Cambio |
|---|---|
| `crates/drakestar-mc/src/lib.rs` | `Dirs::rust_mods()` → `<datos>/rust-mods` |
| `crates/drakestar-mc/src/instances.rs` | campo `rust_mods` (por defecto `false`, las instancias viejas cargan igual), validación (servidor local 26.x y Fabric) y preset `create-rust` |
| `crates/drakestar-mc/src/server.rs` | `ensure_rust_server` (copia el jar modificado), `stage_rust_mods` (servidor) y `stage_client_rust_mods` (loader a `mods/`, mods a `rustmods/`), con tests |
| `crates/drakestar-mc/src/play.rs` | con `rust_mods`, usa el jar modificado y prepara cliente y servidor antes de arrancar |
| `src-tauri/src/lib.rs` | `open_folder("rust-mods")` |
| `src-tauri/tauri.conf.json` | nombre `DrakeStar Rust Mods` e identificador `net.drakes.drakestar.rustmods`: carpeta de datos propia, no comparte nada con el launcher original |
| `ui/src/lib/api.ts` | sin auto-actualización (si no, se reemplazaría por la release oficial); `openFolder('rust-mods')` |
| `ui/src/lib/types.ts` | `rust_mods?: boolean` |
| `ui/src/components/InstanceForm.svelte` | casilla "Mods en Rust" y botón "Abrir carpeta rust-mods" (solo instancias con servidor local) |
| `ui/src/lib/i18n.svelte.ts` | textos en español e inglés |

## Cómo probar Create en Rust

1. Compila el launcher: `cd ui && npm ci && npm run build`, luego `ui/node_modules/.bin/tauri build --debug --no-bundle`,
   y ejecuta `target/debug/drakestar-launcher.exe`.
2. Abre la carpeta `rust-mods` (botón en la instancia) y pon:
   - `drakespurpur-rust-mods.jar`: el `purpur-paperclip-*.jar` de `Testing Zone/DrakesPurpur - Modificated`;
   - `drakes-rust-loader-0.1.0.jar`: de `Mods/Create In Rust/dist/mods/`;
   - `create_rs.dll`: de `Mods/Create In Rust/dist/rustmods/`.
3. Agrega una cuenta (offline basta para el servidor local).
4. Elige **"Create en Rust (solitario)"** y pulsa JUGAR. La primera vez baja Java 25, Minecraft 26.2, Fabric y
   Fabric API.
5. En el juego, la pestaña de creativo "Create (Rust)" trae los bloques; también se fabrican con las recetas de Create.

## Límites conocidos

- Sin auto-actualización: para traer cambios del launcher original hay que fusionar `main` a mano.
- El servidor local necesita Java 25 y unos 3 GB de RAM libres.
- El loader y los mods no se bajan de internet: hay que ponerlos en `rust-mods/` (todavía no hay releases).
