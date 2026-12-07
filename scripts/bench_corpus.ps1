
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
