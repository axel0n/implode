# Implode browser benchmark

A local web UI comparing the installed Implode CLI against Brotli 11. The
site-pack lab uses `esbuild` and `html-minifier-terser` for the minified Brotli
candidate.

```powershell
# one-time WASM target
rustup target add wasm32-unknown-unknown

# from the repo root, after a release build
powershell -ExecutionPolicy Bypass -File scripts/build-release.ps1
powershell -ExecutionPolicy Bypass -File browser/build.ps1
cd browser
npm install
node server.mjs
# open http://127.0.0.1:4173
```

Or:

```powershell
cd browser
npm start
```

Route smoke test:

```powershell
cd browser
npm run check-routes
```

The route check validates every route pack and its entry count.

The server uses Node's built-in `zlib.brotliCompressSync` for the Brotli side
and invokes the local `implode.exe` for the Implode side. Uploaded bytes stay on
the machine; the server only listens on `127.0.0.1`.

The page has two built-in samples (a BOM-prefixed line log and structured binary
data), plus drag-and-drop/upload for your own files. Results show compressed
size, ratio, wall time, round-trip verification, and the size winner.

The **Photon web asset pipeline** section scans the local Voidex website by
default (`../voidex/website`, override with `WEB_ROOT`). It precompresses
HTML/CSS/JS/JSON/SVG/text assets with Photon; images and fonts are already
compressed, so they bypass Photon and are served verbatim by the site route.
The lab compares each Photon payload to Brotli 11 and fetches/decodes payloads in
the browser through `implode_wasm.wasm`. `photon-stream` is the default web mode;
`photon-browse` is selectable from the mode menu.

Web assets use `--no-metadata` and the compact container: under 1 MiB, a
single-chunk file loses the fixed header and chunk table, keeping only the 2-byte
magic, flags, varints, and checksum. The WASM decoder is built with the
`wasm-release` profile (strip, no debug info, `opt-level=s`): **573 KB**, down
from 2.36 MB.

The **Run browser speed test** button measures per-asset `fetch + decode` in the
browser. Photon timing is split into HTTP fetch and WASM decode; Brotli timing is
fetch plus the browser's built-in native decode. The service-worker demo at
`/photon-demo.html` intercepts `/photon-site/` requests and serves **route-scoped
packs**: the index route stays native Brotli, while lazy routes such as
`/docs.html` use CM and prefetch on link hover. Non-packed images/fonts fall back
to the normal route.

### Site pack and hybrid strategy

The **Build site pack** button creates one `PHT1` pack containing the 44
compressible assets (type-grouped so HTML/CSS/JS neighborhoods stay close in the
LZ window), then measures the candidates:

```text
CM pack           414.1 KB   (real CM, WASM decode ~2.1 s cold)
Min Brotli pack   417.8 KB   (native decode ~9 ms)
photon pack       444.7 KB   (WASM decode ~63-84 ms cold)
brotli pack       426.1 KB   (native decode ~9-12 ms)
per-asset brotli  448.8 KB   (44 requests)
dict pack         470.9 KB   (32 KiB dictionary, 49 ms)
```

The server uses a **speed-first** policy: minified Brotli is native-decoded and
still beats the unminified Brotli pack, so it wins both size and speed against the
baseline. On the current site the strategy is **min-brotli**: **417.8 KB / 9 ms**
versus the unminified Brotli pack **426.1 KB / 9-12 ms**. The CM pack remains the
absolute size leader at **414.1 KB**, but its WASM decode is about **2.1 s**
cold; it is reported and available as the size-first option. The service worker
caches decoded assets in `photon-site-assets-v4` and warms the chosen pack during
install.

The Photon pack still beats per-asset Brotli on size (444.7 KB vs 448.8 KB). A
shared site-trained dictionary is built as another candidate: 32 KiB dictionary,
470.9 KiB pack, 49 ms fetch+decode. Even with the dictionary counted once, its
total did not beat the packed result, so it is reported but not selected. Smaller
1, 2, 4, 8, and 16 KiB dictionaries were also measured and rejected. The pack
layout is type-grouped (HTML/CSS/JS neighborhoods), which is the web-specific
transform in this build.

### Route-scoped packs

The service worker no longer starts with the whole-site pack. It preloads only
the index dependency graph and loads other routes on demand:

```text
index.html route   4 assets   12.5 KiB Brotli, native decode
docs.html route    4 assets   24.3 KiB Brotli / 21.8 KiB CM
```

The first route uses native Brotli for fast first paint. Lazy HTML routes use CM
where its size win is useful; `photon-demo.html` prefetches a route on link hover.
This avoids shipping 44 assets to the homepage when it only needs four.
For lazy CM routes, the client also builds a block manifest: the route pack is
split into 4 independent CM blocks, decoded by four Web Workers in parallel, and
the decoded assets are written into `photon-site-assets-v4`. The docs route is
prefetched on idle and on link hover. A fast lower-memory CM profile was tested
but was slower on these small routes, so the normal profile remains.

A local headless-Chrome run on 2026-11-14 over 44 compressible assets measured:

```text
per-asset Photon   485.6 KB / 168 ms
per-asset Brotli   448.8 KB / 107-142 ms
Photon pack        444.7 KB / 61 ms
Brotli pack        426.1 KB / 9-12 ms
CM pack            414.1 KB / ~2.1 s cold WASM
Min Brotli pack    417.8 KB / 9 ms
decoder load       7 ms warm
wasm               594 KB
```

This is a localhost comparison, so it understates the value of smaller payloads
on a real network. The speed-first pipeline wins both against the original
baseline: **417.8 KiB / 9 ms** versus **426.1 KiB / 9-12 ms**. CM remains the
absolute size leader at **414.1 KiB**, at the cost of first-load decode. The
service worker keeps the decoded asset cache, so CM repeat navigation is fast.

`IMPLODE_EXE` can point the server at another build. The default lookup is:

1. `$env:IMPLODE_EXE`
2. `target/release/implode.exe`
3. `%APPDATA%\npm\node_modules\implode-cli\implode.exe`
