#!/usr/bin/env node
// Descarga y verifica los paquetes oficiales de Horizon fijados en
// horizon-bundle.json dentro de src-tauri/resources/horizon/ para que Tauri
// los empaquete en los instaladores.
//
// Los paquetes se bajan del espejo propio (GitHub release de este repositorio) con
// SHA-256 fijado; si el espejo no responde se intenta el upstream oficial,
// pero el hash tiene que coincidir igual. Nunca se acepta un archivo sin
// verificar.
//
// Uso:
//   node tools/fetch-horizon.mjs                 # plataforma actual
//   node tools/fetch-horizon.mjs --platform macos  # universal: arm64 + x64
//   node tools/fetch-horizon.mjs --platform all
//   node tools/fetch-horizon.mjs --out /tmp/horizon

import { createHash } from 'node:crypto';
import { createReadStream, createWriteStream } from 'node:fs';
import { mkdir, readFile, rename, rm, stat } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const MANIFEST_PATH = join(ROOT, 'horizon-bundle.json');
const DEFAULT_OUT = join(ROOT, 'src-tauri', 'resources', 'horizon');
const UPSTREAM = 'https://github.com/horizon-rust/horizon/releases/download/nightly';

function parseArgs(argv) {
  const args = { platform: 'auto', out: DEFAULT_OUT };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--platform' || a === '-p') args.platform = argv[++i];
    else if (a === '--out' || a === '-o') args.out = argv[++i];
    else if (a === '--help' || a === '-h') {
      console.log('Uso: node tools/fetch-horizon.mjs [--platform auto|linux|windows|windows-arm64|macos|macos-arm64|macos-x64|all|<clave>] [--out <dir>]');
      process.exit(0);
    } else {
      throw new Error(`Argumento desconocido: ${a}`);
    }
  }
  if (!args.platform) throw new Error('Falta el valor de --platform');
  return args;
}

function platformKeys(platform) {
  switch (platform) {
    case 'auto': {
      const os = process.platform === 'darwin' ? 'macos' : process.platform === 'win32' ? 'windows' : process.platform;
      const arch = process.arch === 'arm64' ? 'aarch64' : process.arch === 'x64' ? 'x86_64' : process.arch;
      return [`${os}-${arch}`];
    }
    case 'linux':
      return ['linux-x86_64'];
    case 'windows':
      return ['windows-x86_64'];
    case 'windows-arm64':
      return ['windows-aarch64'];
    case 'macos':
      // La app de macOS es universal: hacen falta los dos paquetes.
      return ['macos-aarch64', 'macos-x86_64'];
    case 'macos-arm64':
      return ['macos-aarch64'];
    case 'macos-x64':
      return ['macos-x86_64'];
    case 'all':
      return ['linux-x86_64', 'windows-x86_64', 'windows-aarch64', 'macos-aarch64', 'macos-x86_64'];
    default:
      return [platform];
  }
}

async function sha256File(path) {
  const hash = createHash('sha256');
  await pipeline(createReadStream(path), hash);
  return hash.digest('hex');
}

async function download(url, dest) {
  const res = await fetch(url, {
    redirect: 'follow',
    headers: { 'User-Agent': 'drakestar-horizon-bundler' },
  });
  if (!res.ok || !res.body) {
    throw new Error(`HTTP ${res.status} al bajar ${url}`);
  }
  const tmp = `${dest}.part`;
  await rm(tmp, { force: true });
  try {
    await pipeline(Readable.fromWeb(res.body), createWriteStream(tmp));
  } catch (e) {
    await rm(tmp, { force: true });
    throw e;
  }
  return tmp;
}

async function fetchPackage(pkg, mirrorBase, outDir) {
  const key = pkg.key;
  const file = pkg.file;
  const expected = pkg.sha256.toLowerCase();
  const dest = join(outDir, file);

  try {
    const st = await stat(dest);
    if (st.isFile()) {
      const got = await sha256File(dest);
      if (got === expected) {
        console.log(`[horizon] ${key}: ${file} ya presente y verificado`);
        return;
      }
      console.warn(`[horizon] ${key}: ${file} no coincide con el SHA-256 fijado; se vuelve a bajar`);
      await rm(dest, { force: true });
    }
  } catch {
    // no existe todavia: se baja
  }

  const sources = [];
  if (mirrorBase) sources.push(`${mirrorBase.replace(/\/+$/, '')}/${file}`);
  sources.push(`${UPSTREAM}/${file}`);

  let lastError = null;
  for (const url of sources) {
    console.log(`[horizon] ${key}: bajando ${file} desde ${url}`);
    try {
      const tmp = await download(url, dest);
      const got = await sha256File(tmp);
      if (got !== expected) {
        await rm(tmp, { force: true });
        lastError = new Error(`SHA-256 no coincide para ${file}: ${got} != ${expected}`);
        console.error(`[horizon] ${lastError.message}`);
        continue;
      }
      await rename(tmp, dest);
      console.log(`[horizon] ${key}: ${file} verificado (${expected.slice(0, 12)}...)`);
      return;
    } catch (e) {
      lastError = e;
      console.error(`[horizon] ${key}: fallo desde ${url}: ${e.message}`);
    }
  }
  throw lastError || new Error(`No se pudo descargar ${file}`);
}

async function main() {
  const { platform, out } = parseArgs(process.argv.slice(2));
  const manifest = JSON.parse(await readFile(MANIFEST_PATH, 'utf8'));
  if (!manifest.packages || typeof manifest.packages !== 'object') {
    throw new Error('horizon-bundle.json no trae packages');
  }
  const keys = platformKeys(platform);
  const packages = keys.map((key) => {
    const p = manifest.packages[key];
    if (!p || !p.file || !/^[0-9a-fA-F]{64}$/.test(p.sha256 || '')) {
      throw new Error(`horizon-bundle.json no trae un paquete valido para ${key}`);
    }
    return { key, file: p.file, sha256: p.sha256 };
  });

  await mkdir(out, { recursive: true });
  const mirror = process.env.DRAKESTAR_HORIZON_MIRROR || manifest.mirror || '';
  for (const pkg of packages) {
    await fetchPackage(pkg, mirror, out);
  }
  console.log(`[horizon] listo: ${packages.length} paquete(s) en ${out}`);
}

main().catch((e) => {
  console.error(`[horizon] ERROR: ${e.message}`);
  process.exit(1);
});
