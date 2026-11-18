# DrakeStar — versión con mods en Rust (pruebas)

Copia del launcher original (`Testing Zone/Drakes - Launcher`, rama `main`) en la rama `rust-mods`.
El original no se tocó. `git log main..rust-mods` y `git diff main` muestran cada cambio.

## Qué hace

Agrega la opción **"Mods en Rust (prueba)"** a las instancias con servidor local de Minecraft 26.x.
Con la opción activada, al pulsar JUGAR el launcher:

1. Usa el DrakesPurpur modificado (con el cargador de mods Rust) de `<datos>/rust-mods/drakespurpur-rust-mods.jar`
   en lugar de bajar la release oficial de DrakesPurpur.
2. Copia los mods (`.dll`, `.so`, `.dylib`) de `<datos>/rust-mods/` a `server/mods/` de la instancia.
   Si quitas un mod de `rust-mods/`, también desaparece del servidor. Otros archivos de `mods/` no se tocan.
3. Arranca el servidor local y entra solo. El servidor envía el resource pack de los mods al entrar.

Hay un preset nuevo, **"Create en Rust (solitario)"** (26.2, puerto 25571), que ya trae la opción activada.

`<datos>` es la carpeta de datos de esta build: `%APPDATA%\net.drakes.drakestar.rustmods` en Windows.

## Cambios

| Archivo | Cambio |
|---|---|
| `crates/drakestar-mc/src/lib.rs` | `Dirs::rust_mods()` → `<datos>/rust-mods` |
| `crates/drakestar-mc/src/instances.rs` | campo `rust_mods` (por defecto `false`, las instancias viejas cargan igual), validación (solo servidor local 26.x) y preset `create-rust` |
| `crates/drakestar-mc/src/server.rs` | `ensure_rust_server` (copia el jar modificado) y `stage_rust_mods` (sincroniza `server/mods/`), con tests |
| `crates/drakestar-mc/src/play.rs` | con `rust_mods`, usa el jar modificado y copia los mods antes de arrancar |
| `src-tauri/src/lib.rs` | `open_folder("rust-mods")` |
| `src-tauri/tauri.conf.json` | nombre `DrakeStar Rust Mods` e identificador `net.drakes.drakestar.rustmods`: carpeta de datos propia, no comparte nada con el launcher original |
| `ui/src/lib/api.ts` | sin auto-actualización (si no, se reemplazaría por la release oficial); `openFolder('rust-mods')` |
| `ui/src/lib/types.ts` | `rust_mods?: boolean` |
| `ui/src/components/InstanceForm.svelte` | casilla "Mods en Rust" y botón "Abrir carpeta rust-mods" (solo instancias con servidor local) |
| `ui/src/lib/i18n.svelte.ts` | textos en español e inglés |

## Cómo probar Create en Rust

1. Ejecuta `target/debug/drakestar-launcher.exe` (o compílalo: `cd ui && npm ci && npm run build`, luego
   `ui/node_modules/.bin/tauri build --debug --no-bundle`).
2. Agrega una cuenta (offline basta para el servidor local).
3. Elige **"Create en Rust (solitario)"** y pulsa JUGAR. La primera vez baja Java 25 y Minecraft 26.2.
4. En el juego: `/mods` muestra `create 0.1.0 activo`. Los ítems se fabrican con las recetas de Create
   (aleación de andesita: andesita + pepitas de hierro en diagonal). El motor creativo no tiene receta;
   como operador:
   `/give @s paper[minecraft:item_model="create:item/creative_motor",minecraft:custom_data={PublicBukkitValues:{"drakes:mod_item":"create:creative_motor"}}]`

`rust-mods/` debe tener `drakespurpur-rust-mods.jar` (el `purpur-paperclip-*.jar` de
`Testing Zone/DrakesPurpur - Modificated`) y `create_rs.dll` (de `Mods/Create In Rust`, `cargo build --release`).

## Límites conocidos

- Sin auto-actualización: para traer cambios del launcher original hay que fusionar `main` a mano.
- El servidor local necesita Java 25 y unos 3 GB de RAM libres.
- La rotura de bloques de los mods es instantánea (sin tiempo de minado).
