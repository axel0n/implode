#!/usr/bin/env sh
set -eu
root="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
prefix="${IMPLODE_PREFIX:-$HOME/.local}"
cd "$root"
cargo build --release -p implode-cli
mkdir -p "$prefix/bin"
install -m 755 "$root/target/release/implode" "$prefix/bin/implode"
echo "Installed: $prefix/bin/implode"
case ":$PATH:" in
  *":$prefix/bin:"*) echo "Already on PATH: $prefix/bin" ;;
  *) echo "Add this to your shell profile: export PATH=\"$prefix/bin:\$PATH\"" ;;
esac
