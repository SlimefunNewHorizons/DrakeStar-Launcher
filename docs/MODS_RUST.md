# Mods en Rust (prueba)

Opción experimental de las instancias Fabric con servidor local de Minecraft 26.x: juega con mods escritos en Rust,
por ahora Create en Rust (`SlimefunNewHorizons/Create-In-Rust`). Está apagada por defecto, así que las instancias de
siempre no cambian.

## Qué hace

Con la opción **"Mods en Rust (prueba)"** activada, al pulsar JUGAR el launcher:

1. Usa el DrakesPurpur con el cargador de mods Rust de `<datos>/rust-mods/drakespurpur-rust-mods.jar`, en vez de bajar
   la release oficial de DrakesPurpur.
2. Copia los mods (`.dll`, `.so`, `.dylib`) de `<datos>/rust-mods/` a `server/mods/` de la instancia.
3. Prepara el cliente (Fabric 26.2 y Fabric API los instala como en cualquier instancia Fabric):
   - copia `drakes-rust-loader-*.jar` de `rust-mods/` a `mods/` de la instancia, y borra las versiones viejas;
   - copia los mismos mods Rust a `<instancia>/rustmods/`, de donde los lee el Drakes Rust Loader.
   Si falta el jar del loader, avisa: el servidor rechaza a los clientes que no tienen los mismos mods (huella distinta).
4. Arranca el servidor local y entra solo. Con esta opción, el servidor no se embebe en el cliente con Fused: corre
   aparte, con su propio jar y sus mods.

Si quitas un mod de `rust-mods/`, también desaparece del servidor y del cliente. Los demás archivos de `mods/` (Fabric
API, mods de rendimiento) no se tocan.

Hay un preset, **"Create en Rust (solitario)"** (26.2, Fabric, puerto 25571), que ya trae la opción activada.

`<datos>` es la carpeta de datos del launcher. El botón "Abrir carpeta rust-mods" de la instancia la abre.

## Cambios

| Archivo | Cambio |
|---|---|
| `crates/drakestar-mc/src/lib.rs` | `Dirs::rust_mods()` → `<datos>/rust-mods` |
| `crates/drakestar-mc/src/instances.rs` | campo `rust_mods` (por defecto `false`, las instancias viejas cargan igual), validación (servidor local 26.x y Fabric) y preset `create-rust` |
| `crates/drakestar-mc/src/server.rs` | `ensure_rust_server` (copia el jar), `stage_rust_mods` (servidor) y `stage_client_rust_mods` (loader a `mods/`, mods a `rustmods/`), con tests |
| `crates/drakestar-mc/src/play.rs` | con `rust_mods`, usa ese jar y prepara cliente y servidor antes de arrancar; sin servidor embebido de Fused |
| `src-tauri/src/lib.rs` | `open_folder("rust-mods")` |
| `ui/src/lib/api.ts` | `openFolder('rust-mods')` |
| `ui/src/lib/types.ts` | `rust_mods?: boolean` |
| `ui/src/components/InstanceForm.svelte` | casilla "Mods en Rust" y botón "Abrir carpeta rust-mods" (solo instancias con servidor local) |
| `ui/src/lib/i18n.svelte.ts` | textos en español e inglés |

## Cómo probar Create en Rust

1. Abre la carpeta `rust-mods` (botón en la instancia) y pon:
   - `drakespurpur-rust-mods.jar`: el `purpur-paperclip-*.jar` compilado de DrakesPurpur, rama `drakes-rust-mods`;
   - `drakes-rust-loader-*.jar` y `create_rs.dll` (o `.so`/`.dylib`): de Create-In-Rust (`loader-fabric` y
     `cargo build --release`).
2. Agrega una cuenta (offline basta para el servidor local).
3. Elige **"Create en Rust (solitario)"** y pulsa JUGAR. La primera vez baja Java 25, Minecraft 26.2, Fabric y
   Fabric API.
4. En el juego, la pestaña de creativo "Create (Rust)" trae los bloques; también se fabrican con las recetas de Create.

## Límites conocidos

- El servidor local necesita Java 25 y unos 3 GB de RAM libres.
- El loader y los mods no se bajan de internet: hay que ponerlos en `rust-mods/` (todavía no hay releases).
