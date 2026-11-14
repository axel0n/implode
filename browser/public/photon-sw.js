import { decodeCm, decodePhoton } from "/photon-decoder.js";
import { parsePhotonPack } from "/photon-pack.js";

const SCOPE = "/photon-site/";
const MODE = "photon-stream";
const ASSET_CACHE = "photon-site-assets-v4";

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

const routeEntries = new Map();
const routePromises = new Map();

function routeCodec(route) {
  // First paint stays native; lazy routes use the size-first CM codec.
  return route === "index.html" ? "brotli" : "cm";
}

async function loadRoute(route, codec = routeCodec(route)) {
  const key = route + ":" + codec;
  if (!routePromises.has(key)) {
    routePromises.set(
      key,
      (async () => {
        const url =
          "/photon-route-pack?route=" +
          encodeURIComponent(route) +
          "&codec=" +
          encodeURIComponent(codec);
        const response = await fetch(url, { cache: "no-store" });
        if (!response.ok) throw new Error("route pack failed: HTTP " + response.status);
        const payload = new Uint8Array(await response.arrayBuffer());
        const decoded = codec === "cm" ? await decodeCm(payload) : payload;
        const pack = parsePhotonPack(decoded);
        for (const entry of pack.entries) routeEntries.set(entry.path, entry);
        return pack;
      })().catch((error) => {
        routePromises.delete(key);
        throw error;
      }),
    );
  }
  return routePromises.get(key);
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      await self.skipWaiting();
      // Index route is enough for first paint; other routes load on navigation.
      await loadRoute("index.html", "brotli").catch(() => {});
    })(),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});
self.addEventListener("message", (event) => {
  const route = event.data?.route;
  if (event.data?.type === "prefetch-route" && typeof route === "string") {
    loadRoute(route).catch(() => {});
  }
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
        let entry = routeEntries.get(assetPath);
        if (!entry && assetPath.endsWith(".html")) {
          try {
            await loadRoute(assetPath);
            entry = routeEntries.get(assetPath);
          } catch {
            // Fall through to the all-site pack.
          }
        }
        if (!entry) {
          const pack = await loadPack();
          entry = pack?.byPath.get(assetPath);
        }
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
