# Tier definitions shared by scripts/make_slices.ps1 and scripts/bench.ps1.
#
# Calling this script *outputs* one ordered hashtable (call it with `&`, do not dot-source):
#
#   $T = & scripts/bench_corpus.ps1
#   $T.T1.files      # the 14 file names for the dev tier
#   $T.T1.slice_mb   # 8  -> corpus-pinned/slices/t1/<flat name>
#
# File names are the ones used by the corpus manifests:
#   * structured files: the manifest path, e.g. "logs/apache.log" (corpus-pinned/structured)
#   * the generated text trio: "text/<name>" (corpus-pinned/text, see make_slices.ps1)
#
# Slice sizes: T0 = first 1 MiB, T1 = 8 MiB, T2 = whole file.
# T1 is 8 MiB and not 4 MiB on purpose: `PARALLEL_THRESHOLD` is exactly 4 MiB, so a 4 MiB
# input is *always* a single chunk and a 4 MiB tier could never exercise the chunking path
# this repo keeps getting bitten by. 8 MiB is the smallest slice that still splits at -j8
# for Balanced (target 4 MiB) and Neutron (8 MiB). `-SliceMb` overrides it.

$t0 = @(
  "logs/apache.log"
  "logs/linux.log"
  "owid-energy.csv"
  "github-2012-01-01-0.json"
  "text/dictsrctext.bin"
  "text/sourcetree.tar"
  "exe/notepad.exe"
  "ghcn-centralpark.dly"
)

$t1 = @(
  "logs/apache.log"
  "logs/linux.log"
  "logs/mac.log"
  "logs/android.log"
  "owid-energy.csv"
  "owid-co2.csv"
  "iem-nyc-2023.csv"
  "github-2012-01-01-0.json"
  "text/dictsrctext.bin"
  "text/sourcetree.tar"
  "text/enwik8-10m.bin"
  "exe/notepad.exe"
  "exe/git.elf"
  "ghcn-centralpark.dly"
)

# T2 = every file in both manifests (the structured manifest is read at runtime).
[ordered]@{
  T0 = [ordered]@{
    title    = "T0 smoke"
    slice_mb = 1
    files    = $t0
    configs  = "fast@0,balanced@0,balanced@5"
    rivals   = "zstd:1,3,9"
    runs     = 1
  }
  T1 = [ordered]@{
    title    = "T1 dev"
    slice_mb = 8
    files    = $t1
    configs  = "fast@0,balanced@0"
    rivals   = "zstd:1,2,3,4,5,6,7,8,9"
    runs     = 5
  }
  T2 = [ordered]@{
    title    = "T2 full"
    slice_mb = 0
    files    = @()
    configs  = "fast@0,balanced@0,neutron@2"
    rivals   = "zstd:1,3,6,9,12,19;xz:6,9"
    runs     = 3
  }
}
