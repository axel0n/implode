# implode-cli

Standalone CLI for the Implode Engine. The npm package installs a global `implode`
command on Windows x64.

```bash
npm install -g implode-cli
implode --help
implode
```

Bare `implode` opens the interactive console. Quick terminal examples:

```bash
implode cmprs file.txt
implode cmprs folder/ other.bin -o bundle.vdx
implode dc bundle.vdx
implode open bundle.vdx
implode info bundle.vdx
implode verify bundle.vdx
implode recompress old.tar.gz                  # auto output + codec
implode sec old.zip --verify                   # auto output for ZIP
implode sec old.tar.gz -o new.tar.zst -c zstd --verify
implode tools
implode tools --download
implode run --benchmrk
```

`implode tools` checks for zstd and WinRAR. `--download` fetches the pinned
zstd build and the official WinRAR installer into `%LOCALAPPDATA%\Implode\tools`.

The bundled binary is the same standalone `implode.exe` from the project release.
No Voidex installation is required.
