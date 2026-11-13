"use strict";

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
  $("result-name").textContent = `${data.name} · ${formatBytes(data.inputBytes)}`;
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

(async () => {
  try {
    const response = await fetch("/api/health");
    const health = await response.json();
    if (!response.ok || !health.ok) throw new Error(health.error || "engine offline");
    status.textContent = `${health.version} · local`;
    status.className = "status ok";
  } catch (error) {
    status.textContent = `engine offline: ${error.message || error}`;
    status.className = "status bad";
  }
})();
