# Implode browser benchmark

A local, dependency-free web UI comparing the installed Implode CLI against
Brotli 11 on the same file.

```powershell
# from the repo root, after a release build
powershell -ExecutionPolicy Bypass -File scripts/build-release.ps1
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

`IMPLODE_EXE` can point the server at another build. The default lookup is:

1. `$env:IMPLODE_EXE`
2. `target/release/implode.exe`
3. `%APPDATA%\npm\node_modules\implode-cli\implode.exe`
