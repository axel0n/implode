import { decodeCm, decodePhoton } from "/photon-decoder.js";
import { parsePhotonPack } from "/photon-pack.js";

const SCOPE = "/photon-site/";
const MODE = "photon-stream";
const ASSET_CACHE = "photon-site-assets-v3";

let statsPromise;
let packPromise;

async function siteStats() {
  if (!statsPromise) {
    statsPromise = fetch(`/api/site-pack?mode=${MODE}`, { cache: "no-store" }).then(
      (response) => {
        if (!response.ok) throw new Error(`site pack stats failed: HTTP ${response.status}`);
        return response.json();
      },
    );
  }
  return statsPromise;
}

/**
 * Fetch the single site pack chosen by the server's hybrid strategy.
 * Photon packs are decoded with the WASM decoder; Brotli packs are decoded
 * natively by the fetch stack before they reach the service worker.
 */
async function loadPack() {
  if (!packPromise) {
    packPromise = (async () => {
      const stats = await siteStats();
      if (stats.strategy === "per-asset") return null;
      const endpoint =
        stats.strategy === "cm-pack"
          ? "/photon-cm-pack"
          : stats.strategy === "min-brotli"
            ? "/photon-min-pack"
            : stats.strategy === "photon-pack"
              ? "/photon-pack"
            : stats.strategy === "dict-pack"
              ? "/photon-dict-pack"
              : "/brotli-pack";
      const response = await fetch(`${endpoint}?mode=${MODE}`, { cache: "no-store" });
      if (!response.ok) throw new Error(`site pack fetch failed: HTTP ${response.status}`);
      const payload = new Uint8Array(await response.arrayBuffer());
      const decoded =
        stats.strategy === "cm-pack"
          ? await decodeCm(payload)
          : stats.strategy === "photon-pack" || stats.strategy === "dict-pack"
            ? await decodePhoton(payload)
            : payload;
      return parsePhotonPack(decoded);
    })().catch((error) => {
      packPromise = null;
      throw error;
    });
  }
  return packPromise;
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      await self.skipWaiting();
      // Warm the selected site pack while the demo page is still loading.
      await loadPack().catch(() => {});
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("fetch", (event) => {
  const url = new URL(event.request.url);
  if (
    event.request.method !== "GET" ||
    url.origin !== self.location.origin ||
    !url.pathname.startsWith(SCOPE)
  ) {
    return;
  }

  const assetPath = decodeURIComponent(url.pathname.slice(SCOPE.length)) || "index.html";
  event.respondWith(
    (async () => {
      const cache = await caches.open(ASSET_CACHE);
      const cached = await cache.match(event.request);
      if (cached) return cached;

      try {
        const pack = await loadPack();
        const entry = pack?.byPath.get(assetPath);
        if (!entry) return fetch(event.request);
        const response = new Response(entry.bytes, {
          status: 200,
          headers: {
            "content-type": entry.type || "application/octet-stream",
            "content-length": String(entry.length),
            "x-photon-pack": "1",
            "cache-control": "no-store",
          },
        });
        await cache.put(event.request, response.clone());
        return response;
      } catch {
        return fetch(event.request);
      }
    })(),
  );
});
