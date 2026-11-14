"use strict";

import { decodeCm, decodePhoton, photonDecoderLoadMs } from "/photon-decoder.js";
import { parsePhotonPack } from "/photon-pack.js";

const $ = (id) => document.getElementById(id);
const status = $("status");
const drop = $("drop");
const fileInput = $("file");
const mode = $("mode");
const results = $("results");
const log = $("log");
const logBody = $("log-body");

let busy = false;

function formatBytes(value) {
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / (1024 * 1024)).toFixed(2)} MB`;
}

function formatMs(ms) {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(2)} s`;
}

function formatRatio(ratio) {
  return `${(ratio * 100).toFixed(2)}%`;
}

function setBusy(value, message) {
  busy = value;
  fileInput.disabled = value;
  $("sample-text").disabled = value;
  $("sample-binary").disabled = value;
  if (message) {
    status.textContent = message;
    status.className = "status";
  }
}

function showLog(text) {
  if (!text) {
    log.classList.add("hidden");
    return;
  }
  logBody.textContent = text;
  log.classList.remove("hidden");
}

function render(data) {
  results.classList.remove("hidden");
  $("result-name").textContent = `${data.name} | ${formatBytes(data.inputBytes)}`;
  $("implode-mode").textContent = data.mode;
  $("implode-size").textContent = formatBytes(data.implode.bytes);
  $("brotli-size").textContent = formatBytes(data.brotli.bytes);
  $("implode-ratio").textContent = formatRatio(data.implode.ratio);
  $("brotli-ratio").textContent = formatRatio(data.brotli.ratio);
  $("implode-time").textContent = formatMs(data.implode.ms);
  $("brotli-time").textContent = formatMs(data.brotli.ms);
  $("implode-verified").textContent = data.implode.verified ? "yes" : "no";
  $("brotli-verified").textContent = data.brotli.verified ? "yes" : "no";
  $("input-size").textContent = `input ${formatBytes(data.inputBytes)}`;

  const max = Math.max(data.implode.bytes, data.brotli.bytes, 1);
  $("implode-bar").style.width = `${Math.max(2, (data.implode.bytes / max) * 100)}%`;
  $("brotli-bar").style.width = `${Math.max(2, (data.brotli.bytes / max) * 100)}%`;

  const delta = data.brotli.bytes - data.implode.bytes;
  const deltaText =
    delta > 0
      ? `${formatBytes(delta)} smaller than Brotli`
      : delta < 0
        ? `${formatBytes(-delta)} larger than Brotli`
        : "same size as Brotli";
  $("delta").textContent = deltaText;

  const winner = $("winner");
  winner.className = "winner";
  if (data.winner === "implode") {
    winner.textContent = "IMPLODE WINS SIZE";
  } else if (data.winner === "brotli") {
    winner.textContent = "BROTLI WINS SIZE";
    winner.classList.add("brotli");
  } else {
    winner.textContent = "SIZE TIE";
  }
  showLog(data.implodeOutput);
}

async function compare(file, displayName) {
  if (busy || !file) return;
  if (file.size === 0) {
    showLog("empty files cannot be compared");
    return;
  }
  setBusy(true, `compressing ${displayName} with ${mode.value}...`);
  try {
    const response = await fetch(
      `/api/compare?name=${encodeURIComponent(displayName)}&mode=${encodeURIComponent(mode.value)}`,
      { method: "POST", body: file },
    );
    const data = await response.json();
    if (!response.ok || !data.ok) throw new Error(data.error || "comparison failed");
    render(data);
    status.textContent = "comparison complete";
    status.className = "status ok";
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "status bad";
    showLog(status.textContent);
    results.classList.add("hidden");
  } finally {
    setBusy(false);
  }
}

async function useFile(file) {
  if (!file) return;
  await compare(file, file.name || "upload.bin");
}

fileInput.addEventListener("change", () => useFile(fileInput.files?.[0]));

for (const event of ["dragenter", "dragover"]) {
  drop.addEventListener(event, (e) => {
    e.preventDefault();
    drop.classList.add("dragging");
  });
}
for (const event of ["dragleave", "drop"]) {
  drop.addEventListener(event, (e) => {
    e.preventDefault();
    drop.classList.remove("dragging");
  });
}
drop.addEventListener("drop", (e) => useFile(e.dataTransfer?.files?.[0]));

$("sample-text").addEventListener("click", () => {
  let text = "\uFEFF";
  for (let i = 0; i < 26000; i++) {
    text += `record ${i} alpha beta gamma delta ${(i * 7919) % 100000} lorem ipsum dolor sit amet\r\n`;
  }
  useFile(new File([text], "implode-sample-log.txt", { type: "text/plain" }));
});

$("sample-binary").addEventListener("click", () => {
  const bytes = new Uint8Array(2 * 1024 * 1024);
  let value = 0x12345678;
  for (let i = 0; i < bytes.length; i++) {
    value = (value * 1664525 + 1013904223) >>> 0;
    bytes[i] = i % 17 === 0 ? value & 0xff : (i * 13 + (value >>> 24)) & 0xff;
  }
  useFile(new File([bytes], "implode-sample-binary.bin", { type: "application/octet-stream" }));
});

$("clear-log").addEventListener("click", () => showLog(""));

function webMode() {
  return ["photon-stream", "photon-browse"].includes(mode.value)
    ? mode.value
    : "photon-stream";
}

function webAssetUrl(path, kind = "photon") {
  const endpoint = kind === "photon" ? "photon-asset" : kind === "brotli" ? "brotli-asset" : "raw-asset";
  return `/${endpoint}?path=${encodeURIComponent(path)}&mode=${encodeURIComponent(webMode())}`;
}

async function decodeAsset(asset, button, status) {
  button.disabled = true;
  status.textContent = "fetching...";
  try {
    const response = await fetch(webAssetUrl(asset.path));
    if (!response.ok) throw new Error(`fetch failed: HTTP ${response.status}`);
    const payload = new Uint8Array(await response.arrayBuffer());
    const started = performance.now();
    const decoded = await decodePhoton(payload);
    const elapsed = performance.now() - started;
    if (decoded.length !== asset.inputBytes) {
      throw new Error(`decoded ${decoded.length}, expected ${asset.inputBytes}`);
    }
    status.textContent = `${formatMs(elapsed)} | ${formatBytes(decoded.length)}`;
    status.className = "decoded good";
    const preview = new TextDecoder().decode(decoded.slice(0, 1200));
    showLog(
      `PHOTON BROWSER DECODE\n` +
        `asset: ${asset.path}\n` +
        `payload: ${formatBytes(payload.length)}\n` +
        `decoded: ${formatBytes(decoded.length)}\n` +
        `time: ${formatMs(elapsed)}\n\n${preview}`,
    );
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "decoded bad";
  } finally {
    button.disabled = false;
  }
}

async function measureAsset(asset, button, status) {
  button.disabled = true;
  status.textContent = "timing...";
  try {
    const photonStart = performance.now();
    const photonResponse = await fetch(webAssetUrl(asset.path, "photon"));
    if (!photonResponse.ok) throw new Error(`photon fetch failed: HTTP ${photonResponse.status}`);
    const payload = new Uint8Array(await photonResponse.arrayBuffer());
    const decodeStart = performance.now();
    const photonFetchMs = decodeStart - photonStart;
    const decoded = await decodePhoton(payload);
    if (decoded.length !== asset.inputBytes) {
      throw new Error(`photon decoded ${decoded.length}, expected ${asset.inputBytes}`);
    }
    const photonDecodeMs = performance.now() - decodeStart;
    const photonMs = photonFetchMs + photonDecodeMs;

    const brotliStart = performance.now();
    const brotliResponse = await fetch(webAssetUrl(asset.path, "brotli"));
    if (!brotliResponse.ok) throw new Error(`brotli fetch failed: HTTP ${brotliResponse.status}`);
    const brotli = await brotliResponse.arrayBuffer();
    if (brotli.byteLength !== asset.inputBytes) {
      throw new Error(`brotli decoded ${brotli.byteLength}, expected ${asset.inputBytes}`);
    }
    const brotliMs = performance.now() - brotliStart;

    status.textContent = `P ${formatMs(photonMs)} | B ${formatMs(brotliMs)}`;
    status.className = `decoded ${photonMs <= brotliMs ? "good" : "bad"}`;
    return { photonMs, brotliMs, photonFetchMs, photonDecodeMs };
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "decoded bad";
    throw error;
  } finally {
    button.disabled = false;
  }
}

let currentWeb = null;
const webSpeedNodes = new Map();

function renderWeb(data) {
  $("web-summary").classList.remove("hidden");
  $("web-table-wrap").classList.remove("hidden");
  $("web-root").textContent = `root: ${data.root}`;
  $("web-original").textContent = formatBytes(data.totals.inputBytes);
  $("web-photon").textContent = formatBytes(data.totals.photonBytes);
  $("web-brotli").textContent = formatBytes(data.totals.brotliBytes);
  $("web-winner").textContent =
    data.totals.photonBytes < data.totals.brotliBytes
      ? "photon"
      : data.totals.brotliBytes < data.totals.photonBytes
        ? "brotli"
        : "tie";
  for (const id of [
    "web-photon-speed",
    "web-brotli-speed",
    "web-speed-winner",
    "web-decoder-load",
  ]) {
    $(id).textContent = "—";
  }
  $("run-speed").disabled = false;

  currentWeb = data;
  webSpeedNodes.clear();
  const body = $("web-table");
  body.replaceChildren();
  for (const asset of data.assets) {
    const row = document.createElement("tr");
    const cells = [
      asset.path,
      formatBytes(asset.inputBytes),
      formatBytes(asset.photonBytes),
      formatBytes(asset.brotliBytes),
    ];
    for (const [index, value] of cells.entries()) {
      const cell = document.createElement("td");
      cell.textContent = value;
      if (index > 0) cell.className = "num";
      row.appendChild(cell);
    }
    const delta = document.createElement("td");
    const bytes = asset.brotliBytes - asset.photonBytes;
    delta.textContent =
      bytes > 0 ? `−${formatBytes(bytes)}` : bytes < 0 ? `+${formatBytes(-bytes)}` : "0";
    delta.className = `num ${bytes >= 0 ? "good" : "bad"}`;
    row.appendChild(delta);

    const speedCell = document.createElement("td");
    const speedButton = document.createElement("button");
    speedButton.className = "decode";
    speedButton.textContent = "time";
    const speedStatus = document.createElement("span");
    speedStatus.className = "decoded";
    speedStatus.textContent = " ";
    speedButton.addEventListener("click", () => measureAsset(asset, speedButton, speedStatus));
    speedCell.append(speedButton, speedStatus);
    row.appendChild(speedCell);
    webSpeedNodes.set(asset.path, {
      asset,
      button: speedButton,
      status: speedStatus,
    });

    const decodeCell = document.createElement("td");
    const button = document.createElement("button");
    button.className = "decode";
    button.textContent = "decode";
    const status = document.createElement("span");
    status.className = "decoded";
    status.textContent = " ";
    button.addEventListener("click", () => decodeAsset(asset, button, status));
    decodeCell.append(button, status);
    row.appendChild(decodeCell);
    body.appendChild(row);
  }

  const ratio =
    data.totals.brotliBytes > 0 ? data.totals.photonBytes / data.totals.brotliBytes : 1;
  showLog(
    `PHOTON WEB ASSETS\n` +
      `root: ${data.root}\n` +
      `mode: ${data.mode}\n` +
      `${data.assets.length} assets\n` +
      `photon/brotli: ${(ratio * 100).toFixed(1)}%\n` +
      `wasm decoder: ${formatBytes(data.wasmBytes)}\n` +
      `\nClick decode on a row to fetch the Photon payload and decode it in the browser.`,
  );
}

$("run-web").addEventListener("click", async () => {
  const button = $("run-web");
  if (button.disabled) return;
  button.disabled = true;
  status.textContent = "precompressing website assets...";
  status.className = "status";
  try {
    const response = await fetch(`/api/web-assets?mode=${encodeURIComponent(webMode())}`);
    const data = await response.json();
    if (!response.ok || !data.ok) throw new Error(data.error || "web benchmark failed");
    renderWeb(data);
    status.textContent = "web assets ready";
    status.className = "status ok";
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "status bad";
    showLog(status.textContent);
  } finally {
    button.disabled = false;
  }
});

$("run-speed").addEventListener("click", async () => {
  if (!currentWeb) return;
  const button = $("run-speed");
  button.disabled = true;
  status.textContent = "measuring browser fetch + decode...";
  status.className = "status";
  let photonTotal = 0;
  let photonFetchTotal = 0;
  let photonDecodeTotal = 0;
  let brotliTotal = 0;
  try {
    for (const asset of currentWeb.assets) {
      const node = webSpeedNodes.get(asset.path);
      if (!node) continue;
      status.textContent = `browser timing ${asset.path}...`;
      const result = await measureAsset(asset, node.button, node.status);
      photonTotal += result.photonMs;
      photonFetchTotal += result.photonFetchMs;
      photonDecodeTotal += result.photonDecodeMs;
      brotliTotal += result.brotliMs;
    }
    $("web-photon-speed").textContent = formatMs(photonTotal);
    $("web-brotli-speed").textContent = formatMs(brotliTotal);
    $("web-speed-winner").textContent =
      photonTotal < brotliTotal ? "photon" : brotliTotal < photonTotal ? "brotli" : "tie";
    $("web-decoder-load").textContent = formatMs(photonDecoderLoadMs());
    status.textContent = `browser speed complete | photon ${formatMs(photonTotal)} | brotli ${formatMs(brotliTotal)}`;
    status.className = "status ok";
    showLog(
      `BROWSER FETCH + DECODE\n` +
        `mode: ${currentWeb.mode}\n` +
        `assets: ${currentWeb.assets.length}\n` +
        `photon fetch: ${formatMs(photonFetchTotal)}\n` +
        `photon decode: ${formatMs(photonDecodeTotal)}\n` +
        `photon total: ${formatMs(photonTotal)}\n` +
        `brotli fetch + native decode: ${formatMs(brotliTotal)}\n` +
        `decoder load: ${formatMs(photonDecoderLoadMs())}\n` +
        `\nPhoton times include fetch plus WASM decode. Brotli timing is fetch plus\n` +
        `the browser's built-in decoder, so it is the closest end-to-end comparison.`,
    );
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "status bad";
    showLog(status.textContent);
  } finally {
    button.disabled = false;
  }
});

$("run-pack").addEventListener("click", async () => {
  const button = $("run-pack");
  if (button.disabled) return;
  button.disabled = true;
  status.textContent = "building site pack...";
  status.className = "status";
  try {
    const statsResponse = await fetch(`/api/site-pack?mode=${encodeURIComponent(webMode())}`);
    const stats = await statsResponse.json();
    if (!statsResponse.ok || !stats.ok) throw new Error(stats.error || "site pack failed");
    $("pack-summary").classList.remove("hidden");
    $("pack-photon").textContent = formatBytes(stats.photonPackBytes);
    $("pack-brotli").textContent = formatBytes(stats.brotliPackBytes);
    $("pack-assets").textContent = formatBytes(stats.perAssetBrotliBytes);
    $("pack-strategy").textContent = stats.strategy;
    $("pack-count").textContent = String(stats.assets);
    $("pack-verified").textContent = stats.verified ? "yes" : "no";
    $("pack-min").textContent =
      stats.minBrotliPackBytes === null ? "-" : formatBytes(stats.minBrotliPackBytes);
    $("pack-cm").textContent =
      stats.cmPackBytes === null ? "—" : formatBytes(stats.cmPackBytes);
    $("pack-dict").textContent =
      stats.dictPackBytes === null ? "—" : formatBytes(stats.dictPackBytes);
    $("pack-dict-bytes").textContent =
      stats.dictionaryBytes > 0 ? formatBytes(stats.dictionaryBytes) : "—";
    $("pack-layout").textContent = stats.layout || "path";

    if (stats.strategy === "per-asset") {
      $("pack-speed").textContent = "per-asset wins";
      $("pack-decode").textContent = "—";
      showLog(
        `SITE PACK\\nper-asset strategy is smaller (${formatBytes(stats.perAssetBrotliBytes)}); no pack fetched.`,
      );
      status.textContent = "per-asset strategy wins";
      status.className = "status ok";
      return;
    }

    const endpoint =
      stats.strategy === "min-brotli"
        ? "/photon-min-pack"
        : stats.strategy === "cm-pack"
          ? "/photon-cm-pack"
        : stats.strategy === "photon-pack"
          ? "/photon-pack"
          : stats.strategy === "dict-pack"
            ? "/photon-dict-pack"
            : "/brotli-pack";
    const fetchStart = performance.now();
    const response = await fetch(`${endpoint}?mode=${encodeURIComponent(webMode())}`);
    if (!response.ok) throw new Error(`pack fetch failed: HTTP ${response.status}`);
    const payload = new Uint8Array(await response.arrayBuffer());
    const fetchMs = performance.now() - fetchStart;

    const decodeStart = performance.now();
    const decoded =
      stats.strategy === "cm-pack"
        ? await decodeCm(payload)
        : stats.strategy === "photon-pack" || stats.strategy === "dict-pack"
          ? await decodePhoton(payload)
          : payload;
    const decodeMs = performance.now() - decodeStart;

    const parseStart = performance.now();
    const pack = parsePhotonPack(decoded);
    const parseMs = performance.now() - parseStart;
    const expectedOriginal = stats.strategy === "min-brotli"
      ? stats.minPackOriginalBytes
      : stats.packOriginalBytes;
    if (decoded.length !== expectedOriginal) {
      throw new Error(`pack decoded to ${decoded.length}, expected ${expectedOriginal}`);
    }
    if (pack.entries.length !== stats.assets) {
      throw new Error(`pack has ${pack.entries.length} entries, expected ${stats.assets}`);
    }
    for (const entry of pack.entries) {
      if (entry.bytes.length !== entry.length) {
        throw new Error(`pack entry ${entry.path} has the wrong length`);
      }
    }

    // Measure the Photon pack even when the hybrid strategy picked Brotli.
    // The comparison needs both numbers, not just the winner.
    let photonPackMs = null;
    if (stats.strategy !== "photon-pack") {
      const photonStart = performance.now();
      const photonResponse = await fetch(`/photon-pack?mode=${encodeURIComponent(webMode())}`);
      if (!photonResponse.ok) throw new Error(`photon pack failed: HTTP ${photonResponse.status}`);
      const photonPayload = new Uint8Array(await photonResponse.arrayBuffer());
      const photonDecoded = await decodePhoton(photonPayload);
      parsePhotonPack(photonDecoded);
      photonPackMs = performance.now() - photonStart;
    }

    let dictPackMs = null;
    if (stats.dictPackBytes !== null && stats.strategy !== "dict-pack") {
      const dictStart = performance.now();
      const dictResponse = await fetch(`/photon-dict-pack?mode=${encodeURIComponent(webMode())}`);
      if (!dictResponse.ok) throw new Error(`dict pack failed: HTTP ${dictResponse.status}`);
      const dictPayload = new Uint8Array(await dictResponse.arrayBuffer());
      const dictDecoded = await decodePhoton(dictPayload);
      parsePhotonPack(dictDecoded);
      dictPackMs = performance.now() - dictStart;
    }

    let cmPackMs = stats.strategy === "cm-pack" ? decodeMs : null;
    if (stats.cmPackBytes !== null && stats.strategy !== "cm-pack") {
      const cmStart = performance.now();
      const cmResponse = await fetch(`/photon-cm-pack?mode=${encodeURIComponent(webMode())}`);
      if (!cmResponse.ok) throw new Error(`CM pack failed: HTTP ${cmResponse.status}`);
      const cmPayload = new Uint8Array(await cmResponse.arrayBuffer());
      const cmDecoded = await decodeCm(cmPayload);
      parsePhotonPack(cmDecoded);
      cmPackMs = performance.now() - cmStart;
    }

    $("pack-speed").textContent = formatMs(fetchMs + decodeMs + parseMs);
    $("pack-decode").textContent = formatMs(decodeMs);
    $("pack-dict-decode").textContent = dictPackMs === null ? "—" : formatMs(dictPackMs);
    $("pack-cm-decode").textContent = cmPackMs === null ? "—" : formatMs(cmPackMs);
    status.textContent = `site pack ready · ${stats.strategy}`;
    status.className = "status ok";
    showLog(
      `SITE PACK\\n` +
        `strategy: ${stats.strategy}\\n` +
        `layout: ${stats.layout || "path"}\\n` +
        `assets: ${stats.assets}\\n` +
        `photon pack: ${formatBytes(stats.photonPackBytes)}\\n` +
        `brotli pack: ${formatBytes(stats.brotliPackBytes)}\\n` +
        `dict pack: ${stats.dictPackBytes === null ? "—" : formatBytes(stats.dictPackBytes)}\\n` +
        `dictionary: ${stats.dictionaryBytes > 0 ? formatBytes(stats.dictionaryBytes) : "—"}\\n` +
        `per-asset brotli: ${formatBytes(stats.perAssetBrotliBytes)}\\n` +
        `payload: ${formatBytes(payload.length)}\\n` +
        `decoded: ${formatBytes(decoded.length)}\\n` +
        `selected fetch: ${formatMs(fetchMs)} · decode: ${formatMs(decodeMs)} · parse: ${formatMs(parseMs)}\\n` +
        `photon pack fetch+decode: ${photonPackMs === null ? "selected" : formatMs(photonPackMs)}\\n` +
        `dict pack fetch+decode: ${dictPackMs === null ? "not measured" : formatMs(dictPackMs)}\\n` +
        `verified: ${stats.verified ? "yes" : "no"}`,
    );
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "status bad";
    showLog(status.textContent);
  } finally {
    button.disabled = false;
  }
});

$("run-routes").addEventListener("click", async () => {
  const button = $("run-routes");
  if (button.disabled) return;
  button.disabled = true;
  status.textContent = "scanning route dependency graphs...";
  status.className = "status";
  try {
    const response = await fetch("/api/routes?stats=1");
    const data = await response.json();
    if (!response.ok || !data.ok) throw new Error(data.error || "route scan failed");
    $("route-panel").classList.remove("hidden");
    const body = $("route-table");
    body.replaceChildren();
    for (const route of data.stats) {
      const row = document.createElement("tr");
      const cells = [
        route.route,
        String(route.assets ?? "?"),
        route.nativeBytes ? formatBytes(route.nativeBytes) : "0 B",
        route.packBytes ? formatBytes(route.packBytes) : route.error || "—",
        route.codec || "brotli",
      ];
      for (const value of cells) {
        const cell = document.createElement("td");
        cell.textContent = value;
        row.appendChild(cell);
      }
      body.appendChild(row);
    }
    status.textContent = "routes ready · " + data.stats.length;
    status.className = "status ok";
  } catch (error) {
    status.textContent = error.message || String(error);
    status.className = "status bad";
    showLog(status.textContent);
  } finally {
    button.disabled = false;
  }
});

(async () => {
  try {
    const response = await fetch("/api/health");
    const health = await response.json();
    if (!response.ok || !health.ok) throw new Error(health.error || "engine offline");
    status.textContent = `${health.version} | local`;
    status.className = "status ok";
  } catch (error) {
    status.textContent = `engine offline: ${error.message || error}`;
    status.className = "status bad";
  }
})();
