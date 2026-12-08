<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.png">
    <img src="docs/assets/hero-light.png" alt="implode" width="720">
  </picture>
</p>

<p align="center">
  <a href="https://www.implode-cli.app">website</a> &nbsp;·&nbsp;
  <a href="https://www.npmjs.com/package/implode-cli">npm</a> &nbsp;·&nbsp;
  <a href="docs/RESULTS.md">results</a> &nbsp;·&nbsp;
  <a href="docs/FORMAT.md">format</a> &nbsp;·&nbsp;
  <a href="CHANGELOG.md">changelog</a>
</p>

<br>

```sh
npm i -g implode-cli
implode compress big.log -o big.vdx
implode decompress big.vdx
```

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/left-dark.png">
  <img src="docs/assets/left-light.png" alt="what's left of 204 MB after compression" width="100%">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/map-dark.png">
  <img src="docs/assets/map-light.png" alt="compressed size against encode time" width="100%">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/kinds-dark.png">
  <img src="docs/assets/kinds-light.png" alt="how much smaller than zstd -22, by kind of data" width="100%">
</picture>

<sub>22 real files, 204 MB: logs, CSVs, executables, SQL, JSON, text. Ryzen 5 3600.
Implode and zstd 1.5.7 on 12 threads; xz 5.8.1 and Brotli 1.1.0 single-threaded (their
default). No dictionaries. Numbers: <a href="docs/RESULTS.md">docs/RESULTS.md</a>.</sub>

<br>

### how

Before matching anything, Implode reshapes the file so repeats line up: CSVs become
columns of deltas, logs become templates plus timestamp differences, x86 code gets
absolute call targets, fixed-width records get "n rows up, same column" offsets.
Then an optimal parse picks matches by their real cost in bits, and small adaptive
models code what's left. Every reshape is tried per chunk and dropped if it doesn't pay.

### modes

| | size | encode | |
|---|---:|---:|---|
| `fast` | 35.8 MB | 9 s | |
| `balanced` | 26.4 MB | 27 s | smaller than zstd -22, 7× quicker |
| **`neutron`** | **24.2 MB** | **60 s** | **default; 1.6× faster than zstd -19** |
| `hadron` | 23.3 MB | 549 s | cold storage; slow to unpack |

`--fast-decode` on any mode: ~5 % bigger, ~3× faster to unpack.

### use

```sh
implode compress file -o file.vdx
implode cmprs dir/ notes.txt -o pack.vdx    # many files
implode decompress pack.vdx
implode list pack.vdx
implode extract pack.vdx dir/a.txt -o out/
implode verify pack.vdx
implode sec old.zip                         # zip, tar.gz, rar, 7z -> .vdx
implode                                     # interactive console
```

From source: `cargo build --release -p implode-cli` (Rust 1.88+).

### honest bits

- Unpacking is about 3× slower than zstd (2.5 s vs 0.8 s for the whole corpus), even after
  the last two releases made it about 30 % faster. `--fast-decode` closes most of the gap.
- npm ships Windows x64 only. Linux builds from source; macOS is untested.
- Newer Implode reads older `.vdx` files; not the other way round.

<br>

<p align="center"><sub>AI was used for optimisation, marketing and documentation purposes.</sub></p>

<p align="center"><sub>MIT or Apache-2.0 · by <a href="https://github.com/axel0n">axel0n</a></sub></p>
