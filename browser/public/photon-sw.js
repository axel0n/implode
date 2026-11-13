import { decodePhoton } from "/photon-decoder.js";

const SCOPE = "/photon-site/";
const MODE = "photon-stream";

self.addEventListener("install", (event) => {
  event.waitUntil(self.skipWaiting());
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
      const response = await fetch(
        `/photon-asset?path=${encodeURIComponent(assetPath)}&mode=${MODE}`,
        { cache: "no-store" },
      );
      if (!response.ok) {
        // Images and fonts are deliberately not Photon-packed; let the normal
        // site route serve them verbatim.
        return fetch(event.request);
      }
      const payload = new Uint8Array(await response.arrayBuffer());
      const decoded = await decodePhoton(payload);
      return new Response(decoded, {
        status: 200,
        headers: {
          "content-type": response.headers.get("x-original-type") || "application/octet-stream",
          "content-length": String(decoded.length),
          "x-photon-decoded": "1",
          "cache-control": "no-store",
        },
      });
    })(),
  );
});
