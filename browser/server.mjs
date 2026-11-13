import { createServer } from "node:http";
import { readFile, writeFile, mkdtemp, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawn } from "node:child_process";
import { brotliCompressSync, constants as zlibConstants } from "node:zlib";
import { performance } from "node:perf_hooks";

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

async function serveStatic(res, pathname) {
  const assets = {
    "/": ["index.html", "text/html; charset=utf-8"],
    "/app.js": ["app.js", "text/javascript; charset=utf-8"],
    "/styles.css": ["styles.css", "text/css; charset=utf-8"],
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
