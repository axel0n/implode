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
implode sec old.zip --verify                   # old.zip -> old.vdx (bundle)
implode compress old.zip                       # same automatic SEC import
implode sec old.tar.gz --verify                # old.tar.gz -> old.tar.vdx
implode recompress old.tar.gz -o new.tar.zst -c zstd --verify  # archive -> archive
implode tools
implode tools --download
implode run --benchmrk
```

`implode tools` checks for zstd and WinRAR. `--download` fetches the pinned
zstd build and the official WinRAR installer into `%LOCALAPPDATA%\Implode\tools`.

The bundled binary is the same standalone `implode.exe` from the project release.
No Voidex installation is required.
