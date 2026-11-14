# Implode browser benchmark

A local, dependency-free web UI comparing the installed Implode CLI against
Brotli 11 on the same file.

```powershell
# one-time WASM target
rustup target add wasm32-unknown-unknown

# from the repo root, after a release build
powershell -ExecutionPolicy Bypass -File scripts/build-release.ps1
powershell -ExecutionPolicy Bypass -File browser/build.ps1
node browser/server.mjs
# open http://127.0.0.1:4173
```

Or:

```powershell
cd browser
npm start
```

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
`/photon-demo.html` intercepts `/photon-site/` requests and returns payloads from
the selected **site pack**; non-pack assets fall back to the normal route.

### Site pack and hybrid strategy

The **Build site pack** button creates one `PHT1` pack containing the 44
compressible assets (type-grouped so HTML/CSS/JS neighborhoods stay close in the
LZ window), then measures the candidates:

```text
CM pack           414.1 KB   (real CM, WASM decode ~1.7 s cold)
photon pack       444.7 KB   (WASM decode ~63-84 ms cold)
brotli pack       426.1 KB   (native decode ~9-12 ms)
per-asset brotli  448.8 KB   (44 requests)
dict pack         470.9 KB   (32 KiB dictionary, 49 ms)
```

The server picks the smallest candidate. On the current site the strategy is
**cm-pack**: the context-mixing codec wins size by about **12 KB** over Brotli,
but its browser decode is about **1.7 s**. The service worker caches decoded
assets in `photon-site-assets-v2` and warms the chosen pack during install, so
repeat navigation is fast; first-load decode is the remaining CM cost.

The Photon pack still beats per-asset Brotli on size (444.7 KB vs 448.8 KB). A
shared site-trained dictionary is built as another candidate: 32 KiB dictionary,
470.9 KiB pack, 49 ms fetch+decode. Even with the dictionary counted once, its
total did not beat the packed result, so it is reported but not selected. Smaller
1, 2, 4, 8, and 16 KiB dictionaries were also measured and rejected. The pack
layout is type-grouped (HTML/CSS/JS neighborhoods), which is the web-specific
transform in this build.

A local headless-Chrome run on 2026-11-14 over 44 compressible assets measured:

```text
per-asset Photon   485.6 KB / 168 ms
per-asset Brotli   448.8 KB / 107-142 ms
Photon pack        444.7 KB / 61 ms
Brotli pack        426.1 KB / 9-12 ms
CM pack            414.1 KB / ~1.7 s cold WASM
decoder load       7 ms warm
wasm               594 KB
```

This is a localhost comparison, so it understates the value of smaller payloads
on a real network. The CM pack is the first real size win over Brotli: **416.2
KiB vs 426.1 KiB**. Its cost is first-load decode time. The service worker keeps
the decoded asset cache, so the trade is explicit: smaller first transfer, slower
first decode, fast repeat navigation.

`IMPLODE_EXE` can point the server at another build. The default lookup is:

1. `$env:IMPLODE_EXE`
2. `target/release/implode.exe`
3. `%APPDATA%\npm\node_modules\implode-cli\implode.exe`
