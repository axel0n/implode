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
default (`../voidex/website`, override with `WEB_ROOT`), precompresses every
HTML/CSS/JS/JSON/SVG/text asset (plus images/fonts for the service-worker demo)
with Photon, compares each payload to Brotli 11, and fetches/decode payloads in
the browser through `implode_wasm.wasm`. `photon-stream` is the default web mode;
`photon-browse` is selectable from the mode menu.

The **Run browser speed test** button measures per-asset `fetch + decode` in the
browser. Photon timing is split into HTTP fetch and WASM decode; Brotli timing is
fetch plus the browser's built-in native decode. The service-worker demo at
`/photon-demo.html` intercepts `/photon-site/` requests and returns
browser-decoded Photon payloads as normal site responses.

A local headless-Chrome run on 2026-11-13 over 53 assets measured:

```text
transfer:  Photon 3.34 MB  |  Brotli 2.98 MB
timing:    Photon 153 ms  |  Brotli 106 ms
           97 ms fetch + 57 ms WASM decode   |  native fetch+decode
decoder load: 8 ms (already warm)
```

This is a localhost comparison, so it understates the value of smaller payloads
on a real network. It also shows the current web cost clearly: Photon loses both
size and time against native Brotli on this small-asset site. The timed result
is intentionally reported as-is; the next work is reducing per-asset overhead
and the 2.36 MB decoder, not hiding the loss.

`IMPLODE_EXE` can point the server at another build. The default lookup is:

1. `$env:IMPLODE_EXE`
2. `target/release/implode.exe`
3. `%APPDATA%\npm\node_modules\implode-cli\implode.exe`
