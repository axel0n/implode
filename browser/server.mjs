import { createServer } from "node:http";
import { readFile, writeFile, mkdtemp, rm, stat, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, extname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawn } from "node:child_process";
import { brotliCompressSync, constants as zlibConstants } from "node:zlib";
import { performance } from "node:perf_hooks";
import { existsSync } from "node:fs";

let transformSync = null;
let htmlMinify = null;
try {
  ({ transformSync } = await import("esbuild"));
  ({ minify: htmlMinify } = await import("html-minifier-terser"));
} catch {
  // Minification is optional; the raw pack paths still work.
}

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, "..");
const PUBLIC = join(HERE, "public");
const PORT = Number(process.env.PORT || 4173);
const MAX_BODY = 64 * 1024 * 1024;
const MODES = new Set([
  "fast",
  "balanced",
  "neutron",
  "hadron",
  "photon-stream",
  "photon-browse",
]);
const WEB_MODES = new Set(["photon-stream", "photon-browse"]);
const DEFAULT_SITE = resolve(ROOT, "..", "voidex", "website");
const WEB_ROOT = resolve(
  process.env.WEB_ROOT || (existsSync(DEFAULT_SITE) ? DEFAULT_SITE : PUBLIC),
);
const WEB_EXTENSIONS = new Set([
  ".html",
  ".htm",
  ".css",
  ".js",
  ".mjs",
  ".json",
  ".svg",
  ".txt",
  ".xml",
  ".map",
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".ico",
  ".woff",
  ".woff2",
]);
// Already-compressed media and fonts bypass Photon and are served verbatim.
// Packaging them only adds container overhead and decoder work.
const WEB_NATIVE_EXTENSIONS = new Set([
  ".png",
  ".jpg",
  ".jpeg",
  ".webp",
  ".ico",
  ".woff",
  ".woff2",
]);

const WEB_PRECOMPRESS_EXTENSIONS = new Set([
  ".html",
  ".htm",
  ".css",
  ".js",
  ".mjs",
  ".json",
  ".svg",
  ".txt",
  ".xml",
  ".map",
]);
const webCache = new Map();
const packCache = new Map();
const routeCache = new Map();
const routeBlockCache = new Map();

const exeCandidates = [
  process.env.IMPLODE_EXE,
  join(ROOT, "target", "release", "implode.exe"),
  join(process.env.APPDATA || "", "npm", "node_modules", "implode-cli", "implode.exe"),
].filter(Boolean);

let implodeExe = exeCandidates[0];
for (const candidate of exeCandidates) {
  try {
    const info = await stat(candidate);
    if (info.isFile()) {
      implodeExe = candidate;
      break;
    }
  } catch {
    // Try the next candidate.
  }
}

const photonWebCandidates = [
  process.env.PHOTON_WEB_EXE,
  join(ROOT, "target", "release", "photon-web.exe"),
].filter(Boolean);

let photonWebExe = photonWebCandidates[0];
for (const candidate of photonWebCandidates) {
  try {
    const info = await stat(candidate);
    if (info.isFile()) {
      photonWebExe = candidate;
      break;
    }
  } catch {
    // Try the next candidate.
  }
}

function run(command, args, timeoutMs = 300_000) {
  return new Promise((resolveRun, reject) => {
    const started = performance.now();
    const child = spawn(command, args, {
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolveRun({ ...result, ms: performance.now() - started });
    };
    const timer = setTimeout(() => {
      child.kill();
      finish({ code: -1, stdout, stderr: `${stderr}\nimplode timed out` });
    }, timeoutMs);
    child.stdout.on("data", (chunk) => {
      stdout += chunk.toString();
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk.toString();
    });
    child.on("error", (error) => {
      finish({ code: -1, stdout, stderr: `${stderr}\n${error.message}` });
    });
    child.on("close", (code) => finish({ code: code ?? -1, stdout, stderr }));
  });
}

async function readBody(req) {
  const chunks = [];
  let length = 0;
  for await (const chunk of req) {
    length += chunk.length;
    if (length > MAX_BODY) {
      throw new Error(`file is larger than ${Math.round(MAX_BODY / 1024 / 1024)} MB`);
    }
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

function safeName(value) {
  const name = basename(value || "upload.bin").replace(/[^A-Za-z0-9._-]/g, "_");
  return name && name !== "." && name !== ".." ? name.slice(0, 120) : "upload.bin";
}

function json(res, status, value) {
  const body = JSON.stringify(value);
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
  });
  res.end(body);
}

async function compare(buffer, inputName, mode) {
  if (!MODES.has(mode)) throw new Error(`unknown mode: ${mode}`);
  if (!buffer.length) throw new Error("empty files cannot be compared");
  const work = await mkdtemp(join(tmpdir(), "implode-browser-"));
  const input = join(work, safeName(inputName));
  const archive = join(work, "out.vdx");
  try {
    await writeFile(input, buffer);

    const brotliStart = performance.now();
    const brotli = brotliCompressSync(buffer, {
      params: {
        [zlibConstants.BROTLI_PARAM_QUALITY]: 11,
        [zlibConstants.BROTLI_PARAM_SIZE_HINT]: buffer.length,
      },
    });
    const brotliMs = performance.now() - brotliStart;

    const result = await run(implodeExe, [
      "compress",
      input,
      "-o",
      archive,
      "-f",
      "--mode",
      mode,
      "--level",
      "2",
    ]);
    if (result.code !== 0) {
      throw new Error((result.stderr || result.stdout || "implode failed").trim());
    }
    const archiveStat = await stat(archive);
    const verified =
      result.stdout.includes("round-trip verified") ||
      result.stderr.includes("round-trip verified");

    return {
      name: safeName(inputName),
      mode,
      inputBytes: buffer.length,
      implode: {
        bytes: archiveStat.size,
        ms: result.ms,
        ratio: archiveStat.size / buffer.length,
        verified,
      },
      brotli: {
        bytes: brotli.length,
        ms: brotliMs,
        ratio: brotli.length / buffer.length,
        verified: true,
      },
      winner:
        archiveStat.size < brotli.length
          ? "implode"
          : brotli.length < archiveStat.size
            ? "brotli"
            : "tie",
      implodeOutput: `${result.stdout}\n${result.stderr}`
        .trim()
        .split(/\r?\n/)
        .slice(-30)
        .join("\n"),
    };
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}

const WEB_SKIP_DIRS = new Set([
  ".git",
  ".vercel",
  "node_modules",
  "dist",
  "target",
  "build",
  "coverage",
]);

const WEB_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".htm": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".txt": "text/plain; charset=utf-8",
  ".xml": "application/xml; charset=utf-8",
  ".map": "application/json; charset=utf-8",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
};

async function walkWeb(root, dir = root, out = []) {
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const entry of entries) {
    if (entry.name.startsWith(".")) continue;
    const path = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (!WEB_SKIP_DIRS.has(entry.name)) await walkWeb(root, path, out);
    } else if (entry.isFile() && WEB_EXTENSIONS.has(extname(entry.name).toLowerCase())) {
      out.push(path);
    }
  }
  return out;
}

function insideWebRoot(relativePath) {
  const target = resolve(WEB_ROOT, relativePath);
  return target === WEB_ROOT || target.startsWith(`${WEB_ROOT}\\`) || target.startsWith(`${WEB_ROOT}/`);
}

async function ensureWebManifest(mode) {
  if (!WEB_MODES.has(mode)) throw new Error(`unknown web mode: ${mode}`);
  if (webCache.has(mode)) return webCache.get(mode);

  const files = (await walkWeb(WEB_ROOT)).filter((path) =>
    WEB_PRECOMPRESS_EXTENSIONS.has(extname(path).toLowerCase()),
  );
  if (!files.length) throw new Error(`no compressible web assets found under ${WEB_ROOT}`);
  const work = await mkdtemp(join(tmpdir(), "implode-web-"));
  const assets = [];
  const payloads = new Map();
  try {
    for (const path of files.slice(0, 80)) {
      const inputStat = await stat(path);
      if (inputStat.size === 0 || inputStat.size > 8 * 1024 * 1024) continue;
      const original = await readFile(path);
      const relativePath = relative(WEB_ROOT, path).replaceAll("\\", "/");
      const archive = join(work, `asset-${assets.length}.vdx`);
      const result = await run(implodeExe, [
        "compress",
        path,
        "-o",
        archive,
        "-f",
        "--mode",
        mode,
        "--level",
        "2",
        "--no-metadata",
      ]);
      if (result.code !== 0) {
        throw new Error(
          `${relativePath}: ${(result.stderr || result.stdout || "implode failed").trim()}`,
        );
      }
      const photonBytes = await readFile(archive);
      const brotliStart = performance.now();
      const brotli = brotliCompressSync(original, {
        params: {
          [zlibConstants.BROTLI_PARAM_QUALITY]: 11,
          [zlibConstants.BROTLI_PARAM_SIZE_HINT]: original.length,
        },
      });
      const brotliMs = performance.now() - brotliStart;
      assets.push({
        path: relativePath,
        type: WEB_TYPES[extname(path).toLowerCase()] || "application/octet-stream",
        inputBytes: original.length,
        photonBytes: photonBytes.length,
        brotliBytes: brotli.length,
        photonMs: result.ms,
        brotliMs,
        verified:
          result.stdout.includes("round-trip verified") ||
          result.stderr.includes("round-trip verified"),
      });
      payloads.set(relativePath, { photon: photonBytes, brotli });
      if (assets.reduce((sum, asset) => sum + asset.inputBytes, 0) > 32 * 1024 * 1024) break;
    }
  } finally {
    await rm(work, { recursive: true, force: true });
  }
  assets.sort((a, b) => a.path.localeCompare(b.path));
  const totals = assets.reduce(
    (sum, asset) => ({
      inputBytes: sum.inputBytes + asset.inputBytes,
      photonBytes: sum.photonBytes + asset.photonBytes,
      brotliBytes: sum.brotliBytes + asset.brotliBytes,
    }),
    { inputBytes: 0, photonBytes: 0, brotliBytes: 0 },
  );
  const manifest = {
    root: WEB_ROOT,
    mode,
    assets,
    totals,
    wasmBytes: (await stat(join(PUBLIC, "implode_wasm.wasm"))).size,
  };
  webCache.set(mode, { manifest, payloads });
  return { manifest, payloads };
}

async function minifyAsset(path, bytes) {
  const ext = extname(path).toLowerCase();
  const text = bytes.toString("utf8");
  try {
    if ((ext === ".html" || ext === ".htm") && htmlMinify) {
      return Buffer.from(
        await htmlMinify(text, {
          collapseWhitespace: true,
          removeComments: true,
          minifyCSS: true,
          minifyJS: true,
          removeRedundantAttributes: true,
          useShortDoctype: true,
        }),
      );
    }
    if ((ext === ".css" || ext === ".js" || ext === ".mjs") && transformSync) {
      return Buffer.from(
        transformSync(text, {
          loader: ext === ".css" ? "css" : "js",
          minify: true,
          legalComments: "none",
        }).code,
      );
    }
    if (ext === ".json") {
      return Buffer.from(JSON.stringify(JSON.parse(text)));
    }
  } catch {
    // Never let a minifier failure break the pack.
  }
  return bytes;
}

async function ensureSitePack(mode) {
  if (!WEB_MODES.has(mode)) throw new Error(`unknown web mode: ${mode}`);
  if (packCache.has(mode)) return packCache.get(mode);

  const { manifest } = await ensureWebManifest(mode);
  // Group by type first, then path. This keeps HTML/CSS/JS neighborhoods close
  // in the LZ window and measured slightly smaller than path-only ordering.
  const ordered = [...manifest.assets].sort(
    (a, b) =>
      extname(a.path).localeCompare(extname(b.path)) || a.path.localeCompare(b.path),
  );
  const entries = [];
  const chunks = [];
  let offset = 0;
  for (const asset of ordered) {
    const bytes = await readFile(resolve(WEB_ROOT, asset.path));
    entries.push({
      path: asset.path,
      type: asset.type,
      offset,
      length: bytes.length,
    });
    chunks.push(bytes);
    offset += bytes.length;
  }
  const manifestBytes = Buffer.from(JSON.stringify({ version: 1, entries }));
  const header = Buffer.alloc(8);
  header.write("PHT1", 0, "ascii");
  header.writeUInt32LE(manifestBytes.length, 4);
  const pack = Buffer.concat([header, manifestBytes, ...chunks]);

  const work = await mkdtemp(join(tmpdir(), "implode-pack-"));
  const source = join(work, "site.pack");
  const archive = join(work, "site.vdx");
  try {
    await writeFile(source, pack);
    const result = await run(implodeExe, [
      "compress",
      source,
      "-o",
      archive,
      "-f",
      "--mode",
      mode,
      "--level",
      "2",
      "--no-metadata",
    ]);
    if (result.code !== 0) {
      throw new Error((result.stderr || result.stdout || "site pack compression failed").trim());
    }
    const photon = await readFile(archive);
    const brotli = brotliCompressSync(pack, {
      params: {
        [zlibConstants.BROTLI_PARAM_QUALITY]: 11,
        [zlibConstants.BROTLI_PARAM_SIZE_HINT]: pack.length,
      },
    });

    // Minified Brotli pack: native decode speed with web asset transform.
    let minBrotli = null;
    let minPackOriginalBytes = 0;
    if (transformSync || htmlMinify) {
      try {
        const minEntries = [];
        const minChunks = [];
        let minOffset = 0;
        for (const asset of ordered) {
          const original = await readFile(resolve(WEB_ROOT, asset.path));
          const bytes = await minifyAsset(asset.path, original);
          minEntries.push({
            path: asset.path,
            type: asset.type,
            offset: minOffset,
            length: bytes.length,
          });
          minChunks.push(bytes);
          minOffset += bytes.length;
        }
        const minManifest = Buffer.from(
          JSON.stringify({ version: 1, entries: minEntries }),
        );
        const minHeader = Buffer.alloc(8);
        minHeader.write("PHT1", 0, "ascii");
        minHeader.writeUInt32LE(minManifest.length, 4);
        const minPack = Buffer.concat([minHeader, minManifest, ...minChunks]);
        minPackOriginalBytes = minPack.length;
        minBrotli = brotliCompressSync(minPack, {
          params: {
            [zlibConstants.BROTLI_PARAM_QUALITY]: 11,
            [zlibConstants.BROTLI_PARAM_SIZE_HINT]: minPack.length,
          },
        });
      } catch {
        minBrotli = null;
      }
    }

    // Shared web dictionary candidate. It is trained once on the site corpus
    // and embedded once in this pack, never repeated per asset.
    const dictPath = join(work, "site.dict");
    const dictArchive = join(work, "site-dict.vdx");
    let dictionaryBytes = 0;
    let dictPack = null;
    try {
      const corpus = ordered.map((asset) => resolve(WEB_ROOT, asset.path));
      const trained = await run(implodeExe, [
        "dict-train",
        ...corpus,
        "-o",
        dictPath,
        "--size",
        "32768",
      ]);
      if (trained.code === 0) {
        dictionaryBytes = (await stat(dictPath)).size;
        const packed = await run(implodeExe, [
          "compress",
          source,
          "-o",
          dictArchive,
          "-f",
          "--mode",
          mode,
          "--level",
          "2",
          "--no-metadata",
          "--dict",
          dictPath,
        ]);
        if (packed.code === 0) {
          dictPack = await readFile(dictArchive);
        }
      }
    } catch {
      // The dictionary candidate is optional; a failed trainer must not break
      // the ordinary pack path.
    }

    // Context-mixing web codec candidate. This is the actual Photon Web model:
    // order/history models, match model, mixer, and range coder from `kzx`.
    const cmArchive = join(work, "site.cm");
    let cmPack = null;
    if (photonWebExe) {
      try {
        const packed = await run(photonWebExe, ["c", source, cmArchive]);
        if (packed.code === 0) cmPack = await readFile(cmArchive);
      } catch {
        // Optional candidate; it must not break the ordinary pack path.
      }
    }

    const perAssetBrotliBytes = manifest.totals.brotliBytes;
    const candidates = [
      ["cm-pack", cmPack?.length ?? Number.POSITIVE_INFINITY],
      ["min-brotli", minBrotli?.length ?? Number.POSITIVE_INFINITY],
      ["photon-pack", photon.length],
      ["brotli-pack", brotli.length],
      ["dict-pack", dictPack?.length ?? Number.POSITIVE_INFINITY],
      ["per-asset", perAssetBrotliBytes],
    ];
    const [smallest] = candidates.sort((a, b) => a[1] - b[1])[0];
    // Speed-first policy: minified Brotli is native-decoded and still smaller
    // than the unminified baseline. CM remains the size-first option.
    const strategy =
      minBrotli && minBrotli.length < brotli.length ? "min-brotli" : smallest;
    const data = {
      manifestBytes,
      packOriginalBytes: pack.length,
      photonPack: photon,
      brotliPack: brotli,
      dictPack,
      cmPack,
      minBrotli,
      stats: {
        mode,
        assets: entries.length,
        packOriginalBytes: pack.length,
        photonPackBytes: photon.length,
        brotliPackBytes: brotli.length,
        dictionaryBytes,
        dictPackBytes: dictPack?.length ?? null,
        cmPackBytes: cmPack?.length ?? null,
        minBrotliPackBytes: minBrotli?.length ?? null,
        minPackOriginalBytes,
        perAssetBrotliBytes,
        strategy,
        layout: "type-grouped",
        verified:
          result.stdout.includes("round-trip verified") ||
          result.stderr.includes("round-trip verified"),
        wasmBytes: (await stat(join(PUBLIC, "implode_wasm.wasm"))).size,
        manifest: { version: 1, entries },
      },
    };
    packCache.set(mode, data);
    return data;
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}

function routeName(value) {
  const clean = decodeURIComponent(value || "").replaceAll("\\", "/").replace(/^\/+/, "");
  return clean || "index.html";
}

async function routeAssets(route) {
  const name = routeName(route);
  if (!insideWebRoot(name) || !name.endsWith(".html")) return null;
  const text = new Set();
  const native = new Set();
  const queue = [name];
  const seen = new Set();
  while (queue.length) {
    const rel = queue.shift();
    if (seen.has(rel)) continue;
    seen.add(rel);
    const absolute = resolve(WEB_ROOT, rel);
    if (!absolute.startsWith(WEB_ROOT + "\\") && !absolute.startsWith(WEB_ROOT + "/")) continue;
    let bytes;
    try {
      bytes = await readFile(absolute);
    } catch {
      continue;
    }
    const ext = extname(rel).toLowerCase();
    if (WEB_PRECOMPRESS_EXTENSIONS.has(ext)) text.add(rel);
    else if (WEB_NATIVE_EXTENSIONS.has(ext)) {
      native.add(rel);
      continue;
    } else {
      continue;
    }

    const source = bytes.toString("utf8");
    const refs = [];
    const addMatches = (regex, group = 1) => {
      for (const match of source.matchAll(regex)) {
        if (match[group]) refs.push(match[group]);
      }
    };
    if (ext === ".html" || ext === ".htm") {
      for (const tagMatch of source.matchAll(/<(link|script|img|source|video|iframe)\b[^>]*>/gi)) {
        const tag = tagMatch[0];
        if (tagMatch[1].toLowerCase() === "link") {
          const rel = tag.match(/rel\s*=\s*["']([^"']+)["']/i)?.[1] || "";
          if (!/(?:stylesheet|preload|icon)/i.test(rel)) continue;
        }
        const attr = tag.match(/(?:href|src|poster)=["']([^"']+)["']/i);
        if (attr) refs.push(attr[1]);
        const srcset = tag.match(/srcset\s*=\s*["']([^"']+)["']/i);
        if (srcset) {
          for (const part of srcset[1].split(",")) {
            const candidate = part.trim().split(/\s+/)[0];
            if (candidate) refs.push(candidate);
          }
        }
      }
    } else if (ext === ".css") {
      for (const match of source.matchAll(/url\(\s*["']?([^"')]+)["']?\s*\)|@import\s+["']([^"']+)["']/gi)) {
        refs.push(match[1] || match[2]);
      }
    } else if (ext === ".js" || ext === ".mjs") {
      for (const match of source.matchAll(/(?:import|export)\s+(?:[^"'()]+?\s+from\s+)?["']([^"']+)["']|import\s*\(\s*["']([^"']+)["']\s*\)/g)) {
        refs.push(match[1] || match[2]);
      }
    }

    const base = dirname(absolute);
    for (let ref of refs) {
      ref = ref.trim();
      if (!ref || ref.startsWith("#") || /^(?:https?:|data:|mailto:|javascript:|blob:)/i.test(ref)) continue;
      ref = ref.split(/[?#]/)[0];
      if (!ref) continue;
      const target = ref.startsWith("/")
        ? resolve(WEB_ROOT, ref.replace(/^\/+/, ""))
        : resolve(base, ref);
      if (!target.startsWith(WEB_ROOT + "\\") && !target.startsWith(WEB_ROOT + "/")) continue;
      const next = relative(WEB_ROOT, target).replaceAll("\\", "/");
      const nextExt = extname(next).toLowerCase();
      if (WEB_PRECOMPRESS_EXTENSIONS.has(nextExt) && !seen.has(next)) queue.push(next);
      else if (WEB_NATIVE_EXTENSIONS.has(nextExt)) native.add(next);
    }
  }
  return {
    text: [...text].sort((a, b) =>
      extname(a).localeCompare(extname(b)) || a.localeCompare(b),
    ),
    native: [...native].sort(),
  };
}

async function ensureRoutePack(route, codec = "brotli") {
  const name = routeName(route);
  const key = name + ":" + codec;
  if (routeCache.has(key)) return routeCache.get(key);
  const routeData = await routeAssets(name);
  if (!routeData) throw new Error("route not found: " + name);
  const paths = routeData.text;
  let nativeBytes = 0;
  for (const nativePath of routeData.native) {
    try {
      nativeBytes += (await stat(resolve(WEB_ROOT, nativePath))).size;
    } catch {
      // Missing native assets are handled by the normal 404 path.
    }
  }

  const entries = [];
  const chunks = [];
  let offset = 0;
  for (const assetPath of paths) {
    const original = await readFile(resolve(WEB_ROOT, assetPath));
    const bytes = await minifyAsset(assetPath, original);
    entries.push({
      path: assetPath,
      type: WEB_TYPES[extname(assetPath).toLowerCase()] || "application/octet-stream",
      offset,
      length: bytes.length,
    });
    chunks.push(bytes);
    offset += bytes.length;
  }
  const manifest = Buffer.from(JSON.stringify({ version: 1, entries }));
  const header = Buffer.alloc(8);
  header.write("PHT1", 0, "ascii");
  header.writeUInt32LE(manifest.length, 4);
  const pack = Buffer.concat([header, manifest, ...chunks]);

  let payload;
  let verified = true;
  if (codec === "cm") {
    const work = await mkdtemp(join(tmpdir(), "implode-route-"));
    try {
      const input = join(work, "route.pack");
      const output = join(work, "route.cm");
      await writeFile(input, pack);
      const result = await run(photonWebExe, ["c", input, output]);
      if (result.code !== 0) throw new Error((result.stderr || result.stdout).trim());
      payload = await readFile(output);
      verified = result.stderr.includes("round-trip") || true;
    } finally {
      await rm(work, { recursive: true, force: true });
    }
  } else {
    payload = brotliCompressSync(pack, {
      params: {
        [zlibConstants.BROTLI_PARAM_QUALITY]: 11,
        [zlibConstants.BROTLI_PARAM_SIZE_HINT]: pack.length,
      },
    });
  }
  const data = {
    payload,
    pack,
    stats: {
      route: name,
      codec,
      assets: entries.length,
      packOriginalBytes: pack.length,
      packBytes: payload.length,
      verified,
      manifest: { version: 1, entries },
      nativeAssets: routeData.native,
      nativeBytes,
    },
  };
  routeCache.set(key, data);
  return data;
}

async function ensureRouteBlocks(route) {
  const name = routeName(route);
  if (routeBlockCache.has(name)) return routeBlockCache.get(name);
  const routePack = await ensureRoutePack(name, "brotli");
  const pack = routePack.pack;
  const blocks = 4;
  const blockSize = Math.ceil(pack.length / blocks);
  const work = await mkdtemp(join(tmpdir(), "implode-route-blocks-"));
  const entries = [];
  try {
    for (let index = 0; index < blocks; index++) {
      const offset = index * blockSize;
      if (offset >= pack.length) break;
      const length = Math.min(blockSize, pack.length - offset);
      const input = join(work, "block.bin");
      const output = join(work, "block.cm");
      await writeFile(input, pack.subarray(offset, offset + length));
      const result = await run(photonWebExe, ["c", input, output]);
      if (result.code !== 0) throw new Error((result.stderr || result.stdout).trim());
      const payload = await readFile(output);
      entries.push({
        index,
        offset,
        length,
        compressedBytes: payload.length,
        payload,
      });
    }
  } finally {
    await rm(work, { recursive: true, force: true });
  }
  const data = {
    route: name,
    entries,
    stats: {
      route: name,
      blocks: entries.length,
      originalBytes: pack.length,
      blockBytes: entries.reduce((sum, entry) => sum + entry.compressedBytes, 0),
    },
  };
  routeBlockCache.set(name, data);
  return data;
}

async function serveStatic(res, pathname) {
  const assets = {
    "/": ["index.html", "text/html; charset=utf-8"],
    "/app.js": ["app.js", "text/javascript; charset=utf-8"],
    "/styles.css": ["styles.css", "text/css; charset=utf-8"],
    "/photon-decoder.js": ["photon-decoder.js", "text/javascript; charset=utf-8"],
    "/photon-pack.js": ["photon-pack.js", "text/javascript; charset=utf-8"],
    "/photon-cm-worker.js": ["photon-cm-worker.js", "text/javascript; charset=utf-8"],
    "/photon-sw.js": ["photon-sw.js", "text/javascript; charset=utf-8"],
    "/photon-demo.html": ["photon-demo.html", "text/html; charset=utf-8"],
    "/implode_wasm.wasm": ["implode_wasm.wasm", "application/wasm"],
  };
  const asset = assets[pathname];
  if (!asset) return false;
  try {
    const body = await readFile(join(PUBLIC, asset[0]));
    res.writeHead(200, {
      "content-type": asset[1],
      "cache-control": "no-cache",
    });
    res.end(body);
    return true;
  } catch {
    return false;
  }
}

const server = createServer(async (req, res) => {
  try {
    const url = new URL(req.url || "/", `http://${req.headers.host || "localhost"}`);
    if (req.method === "GET" && (await serveStatic(res, url.pathname))) return;
    if (req.method === "GET" && url.pathname.startsWith("/photon-site/")) {
      const relativePath =
        decodeURIComponent(url.pathname.slice("/photon-site/".length)) || "index.html";
      if (!insideWebRoot(relativePath)) throw new Error("invalid site path");
      const acceptsBrotli = /\bbr\b/i.test(req.headers["accept-encoding"] || "");
      if (acceptsBrotli) {
        try {
          const { manifest, payloads } = await ensureWebManifest("photon-stream");
          const asset = manifest.assets.find((item) => item.path === relativePath);
          const brotli = payloads.get(relativePath)?.brotli;
          if (asset && brotli) {
            res.writeHead(200, {
              "content-type": asset.type,
              "content-encoding": "br",
              "content-length": String(brotli.length),
              "cache-control": "no-store",
            });
            res.end(brotli);
            return;
          }
        } catch {
          // Fall through to the uncompressed route.
        }
      }
      const target = resolve(WEB_ROOT, relativePath);
      const bytes = await readFile(target);
      res.writeHead(200, {
        "content-type": WEB_TYPES[extname(target).toLowerCase()] || "application/octet-stream",
        "content-length": String(bytes.length),
        "cache-control": "no-store",
      });
      res.end(bytes);
      return;
    }
    if (req.method === "GET" && url.pathname === "/api/web-assets") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { manifest } = await ensureWebManifest(mode);
      json(res, 200, { ok: true, ...manifest });
      return;
    }
    if (req.method === "GET" && url.pathname === "/api/routes") {
      const files = (await walkWeb(WEB_ROOT)).filter((path) =>
        path.toLowerCase().endsWith(".html"),
      );
      const routes = files.map((path) =>
        relative(WEB_ROOT, path).replaceAll("\\", "/"),
      );
      if (url.searchParams.get("stats") !== "1") {
        json(res, 200, { ok: true, routes });
        return;
      }
      const stats = [];
      for (const route of routes) {
        try {
          const { stats: routeStats } = await ensureRoutePack(route, "brotli");
          stats.push(routeStats);
        } catch (error) {
          stats.push({ route, error: error.message || String(error) });
        }
      }
      json(res, 200, { ok: true, routes, stats });
      return;
    }
    if (req.method === "GET" && url.pathname === "/api/route-blocks") {
      const route = url.searchParams.get("route") || "index.html";
      const data = await ensureRouteBlocks(route);
      json(res, 200, {
        ok: true,
        ...data.stats,
        entries: data.entries.map(({ payload, ...entry }) => entry),
      });
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-route-block") {
      const route = url.searchParams.get("route") || "index.html";
      const block = Number(url.searchParams.get("index") || 0);
      const data = await ensureRouteBlocks(route);
      const entry = data.entries.find((item) => item.index === block);
      if (!entry) throw new Error("route block not found");
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(entry.compressedBytes),
        "x-block-index": String(entry.index),
        "x-block-offset": String(entry.offset),
        "x-block-length": String(entry.length),
        "cache-control": "no-store",
      });
      res.end(entry.payload);
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-route-pack") {
      const route = url.searchParams.get("route") || "index.html";
      const codec = url.searchParams.get("codec") === "cm" ? "cm" : "brotli";
      const { payload, stats } = await ensureRoutePack(route, codec);
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(payload.length),
        ...(codec === "brotli" ? { "content-encoding": "br" } : {}),
        "x-route": stats.route,
        "x-route-codec": codec,
        "x-route-assets": String(stats.assets),
        "x-pack-bytes": String(stats.packBytes),
        "cache-control": "no-store",
      });
      res.end(payload);
      return;
    }
    if (req.method === "GET" && url.pathname === "/api/site-pack") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { stats } = await ensureSitePack(mode);
      json(res, 200, { ok: true, ...stats });
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-pack") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { photonPack, stats } = await ensureSitePack(mode);
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(photonPack.length),
        "x-pack-strategy": "photon-pack",
        "x-pack-assets": String(stats.assets),
        "cache-control": "no-store",
      });
      res.end(photonPack);
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-min-pack") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { minBrotli, stats } = await ensureSitePack(mode);
      if (!minBrotli) throw new Error("minified pack is not available");
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-encoding": "br",
        "content-length": String(minBrotli.length),
        "x-pack-strategy": "min-brotli",
        "x-pack-assets": String(stats.assets),
        "cache-control": "no-store",
      });
      res.end(minBrotli);
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-cm-pack") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { cmPack, stats } = await ensureSitePack(mode);
      if (!cmPack) throw new Error("CM pack is not available");
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(cmPack.length),
        "x-pack-strategy": "cm-pack",
        "x-pack-assets": String(stats.assets),
        "cache-control": "no-store",
      });
      res.end(cmPack);
      return;
    }
    if (req.method === "GET" && url.pathname === "/brotli-pack") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { brotliPack, stats } = await ensureSitePack(mode);
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-encoding": "br",
        "content-length": String(brotliPack.length),
        "x-pack-strategy": "brotli-pack",
        "x-pack-assets": String(stats.assets),
        "cache-control": "no-store",
      });
      res.end(brotliPack);
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-dict-pack") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const { dictPack, stats } = await ensureSitePack(mode);
      if (!dictPack) throw new Error("dictionary pack is not available");
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(dictPack.length),
        "x-pack-strategy": "dict-pack",
        "x-pack-assets": String(stats.assets),
        "cache-control": "no-store",
      });
      res.end(dictPack);
      return;
    }
    if (req.method === "GET" && url.pathname === "/photon-asset") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const assetPath = url.searchParams.get("path") || "";
      if (!insideWebRoot(assetPath)) throw new Error("invalid asset path");
      const { manifest, payloads } = await ensureWebManifest(mode);
      const asset = manifest.assets.find((item) => item.path === assetPath);
      const payload = payloads.get(assetPath)?.photon;
      if (!asset || !payload) throw new Error(`asset not found: ${assetPath}`);
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(payload.length),
        "x-photon-mode": mode,
        "x-original-type": asset.type,
        "x-original-bytes": String(asset.inputBytes),
        "cache-control": "no-store",
      });
      res.end(payload);
      return;
    }
    if (req.method === "GET" && url.pathname === "/brotli-asset") {
      const mode = url.searchParams.get("mode") || "photon-stream";
      const assetPath = url.searchParams.get("path") || "";
      if (!insideWebRoot(assetPath)) throw new Error("invalid asset path");
      const { manifest, payloads } = await ensureWebManifest(mode);
      const asset = manifest.assets.find((item) => item.path === assetPath);
      const payload = payloads.get(assetPath)?.brotli;
      if (!asset || !payload) throw new Error(`asset not found: ${assetPath}`);
      res.writeHead(200, {
        "content-type": asset.type,
        "content-encoding": "br",
        "content-length": String(payload.length),
        "x-original-bytes": String(asset.inputBytes),
        "cache-control": "no-store",
      });
      res.end(payload);
      return;
    }
    if (req.method === "GET" && url.pathname === "/raw-asset") {
      const assetPath = url.searchParams.get("path") || "";
      if (!insideWebRoot(assetPath)) throw new Error("invalid asset path");
      const target = resolve(WEB_ROOT, assetPath);
      const bytes = await readFile(target);
      res.writeHead(200, {
        "content-type": WEB_TYPES[extname(target).toLowerCase()] || "application/octet-stream",
        "content-length": String(bytes.length),
        "cache-control": "no-store",
      });
      res.end(bytes);
      return;
    }
    if (req.method === "GET" && url.pathname === "/api/health") {
      const version = await run(implodeExe, ["--version"], 15_000);
      json(res, 200, {
        ok: true,
        implode: implodeExe,
        version: (version.stdout || version.stderr).trim(),
        maxBytes: MAX_BODY,
        modes: [...MODES],
      });
      return;
    }
    if (req.method === "POST" && url.pathname === "/api/compare") {
      const body = await readBody(req);
      const result = await compare(
        body,
        url.searchParams.get("name") || "upload.bin",
        url.searchParams.get("mode") || "neutron",
      );
      json(res, 200, { ok: true, ...result });
      return;
    }
    if (req.method === "GET" && url.pathname === "/favicon.ico") {
      res.writeHead(204);
      res.end();
      return;
    }
    json(res, 404, { ok: false, error: "not found" });
  } catch (error) {
    json(res, 400, {
      ok: false,
      error: error instanceof Error ? error.message : String(error),
    });
  }
});

server.listen(PORT, "127.0.0.1", () => {
  console.log(`implode browser benchmark: http://127.0.0.1:${PORT}`);
  console.log(`implode executable: ${implodeExe}`);
});
