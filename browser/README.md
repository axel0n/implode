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
HTML/CSS/JS/JSON/SVG/text asset with Photon, compares each payload to Brotli 11,
and fetches/decode payloads in the browser through `implode_wasm.wasm`.
`photon-stream` is the default web mode; `photon-browse` is selectable from the
mode menu.

`IMPLODE_EXE` can point the server at another build. The default lookup is:

1. `$env:IMPLODE_EXE`
2. `target/release/implode.exe`
3. `%APPDATA%\npm\node_modules\implode-cli\implode.exe`
