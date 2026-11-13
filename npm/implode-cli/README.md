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
implode list bundle.vdx
implode extract bundle.vdx path/to/file -o out
implode open bundle.vdx
implode info bundle.vdx
implode verify bundle.vdx
implode sec old.zip --verify                   # old.zip -> old.vdx (bundle)
implode compress old.zip                       # same automatic SEC import
implode export-zip old.vdx -o restored.zip     # bundle/preserved ZIP -> ZIP
implode sec old.zip --preserve-container       # byte-identical archive inside .vdx
implode sec old.tar.gz --verify                # old.tar.gz -> old.tar.vdx
implode sec old.rar --verify                   # RAR -> bundle (WinRAR)
implode sec old.7z --verify                    # 7z -> bundle (7-Zip)
implode recompress old.tar.gz -o new.tar.zst -c zstd --verify  # archive -> archive
implode tools
implode tools --download
implode run --benchmrk
```

`implode tools` checks for zstd and WinRAR. `--download` fetches the pinned
zstd build and the official WinRAR installer into `%LOCALAPPDATA%\Implode\tools`.

Custom dictionaries trained with `implode dict-train` are embedded in the archive,
so `verify` and `decompress` work without the original `.dict` file. Files and
folder bundles also restore their original timestamps and filenames.

The bundled binary is the same standalone `implode.exe` from the project release.
No Voidex installation is required.
