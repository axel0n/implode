# Profiling helpers (Windows)

samply records fine on Windows (needs the Windows Performance Toolkit and an
elevated prompt), but it does not resolve `implode.exe`'s own symbols: frames show
up as `fun_<rva>`. These scripts close that gap.

```sh
# 1. record (UAC prompt); 2. build an RVA -> function table from the PDB
samply record -s --unstable-presymbolicate -r 4000 -o prof.json.gz -- \
    target/release/implode.exe compress big.bin -m fast -j1 -f -o out.vdx
python -I scripts/profile/pdb_publics.py target/release/implode.pdb > syms.txt

# 3. self/inclusive time per function (names come from samply; map fun_<rva> via syms.txt)
python -I scripts/profile/prof_top.py prof.json.gz 25

# 4. which instructions inside one function are hot (start rva, size from syms.txt)
python -I scripts/profile/hot_addrs.py prof.json.gz 2268f0 6309
llvm-objdump -d --no-show-raw-insn --start-address=0x1402268f0 --stop-address=0x140226a00 \
    target/release/implode.exe   # image base 0x140000000; from rustup's llvm-tools
```

Single-run wall times on a desktop swing by about 10 %. Compare builds with
interleaved best-of-N runs on one file, never with one run each.
