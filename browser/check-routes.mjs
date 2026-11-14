import { parsePhotonPack } from "./public/photon-pack.js";

const base = process.env.BROWSER_URL || "http://127.0.0.1:4173";
const routes = await (await fetch(base + "/api/routes?stats=1")).json();
if (!routes.ok) throw new Error("route scan failed");
let failed = 0;
for (const route of routes.stats) {
  if (!route.assets || !route.packBytes) {
    console.error("empty route", route);
    failed++;
    continue;
  }
  const response = await fetch(
    base +
      "/photon-route-pack?route=" +
      encodeURIComponent(route.route) +
      "&codec=brotli",
  );
  if (!response.ok) {
    console.error("fetch failed", route.route, response.status);
    failed++;
    continue;
  }
  const pack = parsePhotonPack(new Uint8Array(await response.arrayBuffer()));
  if (pack.entries.length !== route.assets) {
    console.error("entry mismatch", route.route, pack.entries.length, route.assets);
    failed++;
  }
}
console.log(failed ? `${failed} route(s) failed` : `${routes.stats.length} routes OK`);
process.exitCode = failed ? 1 : 0;
