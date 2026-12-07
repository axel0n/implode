#!/usr/bin/env sh
set -eu
cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust/cargo not found. Install from https://rustup.rs and re-run." >&2
  exit 1
fi

echo "== build =="
cargo build --release --workspace

echo "== tests (must be green before any work) =="
cargo test --workspace --release

echo "== competitor tools =="
for t in zstd xz; do
  if command -v "$t" >/dev/null 2>&1; then
    echo "  found: $t ($(command -v "$t"))"
  elif [ -x ".tools/$t/$t" ]; then
    echo "  found: .tools/$t/$t"
  else
    echo "  MISSING (optional): $t — install for competitor comparison (brew/apt/winget)"
  fi
done

echo "== bench =="
./target/release/implode bench --corpus . --modes fast --modes balanced --modes neutron --level 0

echo
echo "Done. See README.md and docs/notes/ for where things stand."