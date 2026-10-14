#!/usr/bin/env bash
# Fetch and prepare standard compression corpora for implode benchmarks.
# Run from repo root: bash scripts/fetch_corpora.sh

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CORPUS_DIR="$ROOT/corpus"
TMP_DIR="$(mktemp -d)"

echo "Working in $TMP_DIR"
cd "$TMP_DIR"

# Helper: make all.bin from a directory of files (sorted concatenation)
make_blob() {
    local name="$1"
    local src_dir="$2"
    local dst="$CORPUS_DIR/$name/all.bin"
    mkdir -p "$CORPUS_DIR/$name"
    echo "  Creating $dst from $src_dir..."
    find "$src_dir" -type f | sort | while read -r f; do cat "$f"; done > "$dst"
    local sz=$(wc -c < "$dst")
    echo "  $name: $sz bytes"
}

# ============ SILESIA CORPUS ============
# http://sun.aei.polsl.pl/~sdeor/index.php?page=silesia
fetch_silesia() {
    echo "=== Fetching Silesia Corpus ==="
    local url="http://sun.aei.polsl.pl/~sdeor/corpus/silesia.zip"
    if ! curl -fsSL "$url" -o silesia.zip; then
        echo "  WARNING: Silesia download failed, skipping"
        return
    fi
    unzip -q silesia.zip -d silesia
    # Silesia has: dickens, mozilla, mr, nci, ooffice, osdb, reymont, samba, sao, webster, xml, x-ray
    for f in silesia/*; do
        [ -f "$f" ] || continue
        local base=$(basename "$f")
        mkdir -p "$CORPUS_DIR/silesia-$base"
        cp "$f" "$CORPUS_DIR/silesia-$base/all.bin"
        echo "  silesia-$base: $(wc -c < "$f") bytes"
    done
}

# ============ ENWIK8 ============
# http://mattmahoney.net/dc/enwik8.zip (100MB)
fetch_enwik8() {
    echo "=== Fetching enwik8 ==="
    local url="http://mattmahoney.net/dc/enwik8.zip"
    if ! curl -fsSL "$url" -o enwik8.zip; then
        echo "  WARNING: enwik8 download failed, skipping"
        return
    fi
    unzip -q enwik8.zip -d enwik8
    mkdir -p "$CORPUS_DIR/enwik8"
    mv enwik8/enwik8 "$CORPUS_DIR/enwik8/all.bin"
    echo "  enwik8: $(wc -c < "$CORPUS_DIR/enwik8/all.bin") bytes"
}

# ============ CALGARY CORPUS ============
# https://corpus.canterbury.ac.nz/resources/calgary.zip
fetch_calgary() {
    echo "=== Fetching Calgary Corpus ==="
    local url="https://corpus.canterbury.ac.nz/resources/calgary.zip"
    if ! curl -fsSL "$url" -o calgary.zip; then
        echo "  WARNING: Calgary download failed, skipping"
        return
    fi
    unzip -q calgary.zip -d calgary
    for f in calgary/*; do
        [ -f "$f" ] || continue
        local base=$(basename "$f")
        mkdir -p "$CORPUS_DIR/calgary-$base"
        cp "$f" "$CORPUS_DIR/calgary-$base/all.bin"
        echo "  calgary-$base: $(wc -c < "$f") bytes"
    done
}

# ============ CANTERBURY CORPUS ============
# https://corpus.canterbury.ac.nz/resources/canterbury.zip
fetch_canterbury() {
    echo "=== Fetching Canterbury Corpus ==="
    local url="https://corpus.canterbury.ac.nz/resources/canterbury.zip"
    if ! curl -fsSL "$url" -o canterbury.zip; then
        echo "  WARNING: Canterbury download failed, skipping"
        return
    fi
    unzip -q canterbury.zip -d canterbury
    for f in canterbury/*; do
        [ -f "$f" ] || continue
        local base=$(basename "$f")
        mkdir -p "$CORPUS_DIR/canterbury-$base"
        cp "$f" "$CORPUS_DIR/canterbury-$base/all.bin"
        echo "  canterbury-$base: $(wc -c < "$f") bytes"
    done
}

# ============ LARGE CANTERBURY ============
# https://corpus.canterbury.ac.nz/resources/large.zip
fetch_large_canterbury() {
    echo "=== Fetching Large Canterbury Corpus ==="
    local url="https://corpus.canterbury.ac.nz/resources/large.zip"
    if ! curl -fsSL "$url" -o large.zip; then
        echo "  WARNING: Large Canterbury download failed, skipping"
        return
    fi
    unzip -q large.zip -d large
    for f in large/*; do
        [ -f "$f" ] || continue
        local base=$(basename "$f")
        mkdir -p "$CORPUS_DIR/large-$base"
        cp "$f" "$CORPUS_DIR/large-$base/all.bin"
        echo "  large-$base: $(wc -c < "$f") bytes"
    done
}

# ============ PROCEDURAL DATA ============
gen_procedural() {
    echo "=== Generating procedural data ==="
    # Use a simple Rust program for deterministic generation
    cat > "$TMP_DIR/gen.rs" << 'RUSTEOF'
use std::fs::File;
use std::io::{Write, BufWriter};

fn main() -> std::io::Result<()> {
    let corpus_dir = std::env::args().nth(1).unwrap();
    
    // xorshift LCG for deterministic pseudo-random
    let mut rng = 0x9e3779b97f4a7c15u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    // 1. Incompressible (LCG bytes)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-incomp/all.bin", corpus_dir))?);
        for _ in 0..200_000 {
            f.write_all(&[(next() >> 56) as u8])?;
        }
    }
    
    // 2. Repetitive with variable prefix
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-rep/all.bin", corpus_dir))?);
        let base = b"line 0: the quick brown fox jumps over the lazy dog\n";
        for i in 0..50_000 {
            let prefix = format!("line {}: ", i).into_bytes();
            f.write_all(&prefix)?;
            f.write_all(base)?;
        }
    }
    
    // 3. Highly periodic (short period)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-periodic-short/all.bin", corpus_dir))?);
        let pat = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        for _ in 0..100_000 { f.write_all(pat)?; }
    }
    
    // 4. Medium period (1KB)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-periodic-med/all.bin", corpus_dir))?);
        let pat: Vec<u8> = (0..1024).map(|i| (i % 256) as u8).collect();
        for _ in 0..2_800 { f.write_all(&pat)?; }
    }
    
    // 5. Long period (64KB)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-periodic-long/all.bin", corpus_dir))?);
        let pat: Vec<u8> = (0..65536).map(|i| (i % 256) as u8).collect();
        for _ in 0..44 { f.write_all(&pat)?; }
    }
    
    // 6. Structured: JSON-like
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-json/all.bin", corpus_dir))?);
        for i in 0..10_000 {
            let obj = format!("{{\"id\":{},\"name\":\"item{}\",\"value\":{},\"tags\":[\"tag{}\",\"tag{}\"]}}\n",
                i, i, i*7, i%100, i%50);
            f.write_all(obj.as_bytes())?;
        }
    }
    
    // 7. Structured: XML-like
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-xml/all.bin", corpus_dir))?);
        for i in 0..5_000 {
            let obj = format!("<record id=\"{}\"><name>item{}</name><value>{}</value></record>\n", i, i, i*13);
            f.write_all(obj.as_bytes())?;
        }
    }
    
    // 8. DNA-like (4-char alphabet, long repeats)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-dna/all.bin", corpus_dir))?); 
        let bases = b"ACGT";
        let mut buf = vec![0u8; 1_000_000];
        for i in 0..buf.len() {
            buf[i] = bases[(i * 7) % 4];
        }
        f.write_all(&buf)?;
    }
    
    // 9. Delta-coded smooth (audio-like)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-delta/all.bin", corpus_dir))?); 
        let mut val = 0i16;
        for _ in 0..500_000 {
            val = val.wrapping_add((next() as i16) & 0xFF);
            f.write_all(&val.to_le_bytes())?;
        }
    }
    
    // 10. Sparse (mostly zeros with occasional spikes)
    {
        let mut f = BufWriter::new(File::create(format!("{}/proc-sparse/all.bin", corpus_dir))?); 
        for _ in 0..2_000_000 {
            let v = if (next() & 0xFFF) == 0 { (next() & 0xFF) as u8 } else { 0 };
            f.write_all(&[v])?;
        }
    }

    Ok(())
}
RUSTEOF

    cd "$TMP_DIR"
    rustc --edition 2021 gen.rs -o gen 2>/dev/null || {
        echo "  WARNING: rustc not available for procedural gen, skipping"
        return
    }
    ./gen "$CORPUS_DIR"
    echo "  Procedural corpora generated"
}

# ============ MAIN ============
echo "Fetching standard compression corpora..."
mkdir -p "$CORPUS_DIR"

fetch_silesia
fetch_enwik8
fetch_calgary
fetch_canterbury
fetch_large_canterbury
gen_procedural

echo ""
echo "=== Summary ==="
ls -la "$CORPUS_DIR"/*/all.bin 2>/dev/null | awk '{print $9, $5}'

# Cleanup
rm -rf "$TMP_DIR"
echo "Done."