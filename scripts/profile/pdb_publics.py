"""Minimal PDB (MSF 7.0) function-symbol reader: prints `rva size name` per function.

usage: python -I pdb_publics.py <file.pdb> > publics.txt
Reads S_PUB32 from the public symbol records and S_LPROC32/S_GPROC32 from every
module stream (Rust functions have internal linkage, so most live only there).
"""
import re
import struct
import sys

NUL = bytes(1)
data = open(sys.argv[1], "rb").read()
assert data.startswith(b"Microsoft C/C++ MSF 7.00\r\n\x1aDS"), "not an MSF 7.0 PDB"
block_size, _fpm, _nblocks, dir_bytes, _unk, block_map_addr = struct.unpack_from("<6I", data, 32)


def blocks(idx_list, size):
    return b"".join(data[b * block_size:(b + 1) * block_size] for b in idx_list)[:size]


n_dir_blocks = -(-dir_bytes // block_size)
dir_block_ids = struct.unpack_from(f"<{n_dir_blocks}I", data, block_map_addr * block_size)
directory = blocks(dir_block_ids, dir_bytes)
n_streams = struct.unpack_from("<I", directory, 0)[0]
sizes = struct.unpack_from(f"<{n_streams}I", directory, 4)
off = 4 + 4 * n_streams
streams = []
for size in sizes:
    if size == 0xFFFFFFFF:
        size = 0
    nb = -(-size // block_size)
    ids = struct.unpack_from(f"<{nb}I", directory, off)
    off += 4 * nb
    streams.append((ids, size))


def stream(i):
    ids, size = streams[i]
    return blocks(ids, size)


def cstr(buf, at):
    return buf[at:buf.index(NUL, at)].decode("utf-8", "replace")


dbi = stream(3)
(_sig, _ver, _age, _gsi, _build, _psi, _dllver, sym_rec_stream, _rbld,
 mod_sz, sc_sz, sm_sz, src_sz, ts_sz, _mfc, dbg_sz, ec_sz) = struct.unpack_from(
    "<iIIHHHHHHiiiiiIii", dbi, 0)
dbg_off = 64 + mod_sz + sc_sz + sm_sz + src_sz + ts_sz + ec_sz
dbg = struct.unpack_from(f"<{dbg_sz // 2}H", dbi, dbg_off)
sect = stream(dbg[5])
section_va = [struct.unpack_from("<I", sect, i * 40 + 12)[0] for i in range(len(sect) // 40)]

funcs = {}  # rva -> (name, size or None)

recs = stream(sym_rec_stream)
p = 0
while p + 4 <= len(recs):
    length, kind = struct.unpack_from("<HH", recs, p)
    if kind == 0x110E:  # S_PUB32
        flags, offset, seg = struct.unpack_from("<IIH", recs, p + 4)
        if flags & 2 and 1 <= seg <= len(section_va):  # cvpsfFunction
            funcs.setdefault(section_va[seg - 1] + offset, (cstr(recs, p + 14), None))
    p += 2 + length

mp = 64
while mp < 64 + mod_sz:
    mod_stream, sym_bytes = struct.unpack_from("<HI", dbi, mp + 34)
    q = dbi.index(NUL, mp + 64) + 1  # module name
    q = dbi.index(NUL, q) + 1  # object file name
    mp = (q + 3) & ~3
    if mod_stream == 0xFFFF or sym_bytes == 0:
        continue
    ms = stream(mod_stream)[:sym_bytes]
    r = 4  # CV signature
    while r + 4 <= len(ms):
        length, kind = struct.unpack_from("<HH", ms, r)
        if length < 2:
            break
        if kind in (0x110F, 0x1110, 0x1146, 0x1147):  # S_LPROC32/S_GPROC32 (+ _ID)
            code_size = struct.unpack_from("<I", ms, r + 16)[0]
            offset, seg = struct.unpack_from("<IH", ms, r + 32)
            if 1 <= seg <= len(section_va):
                funcs[section_va[seg - 1] + offset] = (cstr(ms, r + 39), code_size)
        r += 2 + length


def demangle(name):
    """Rust legacy mangling `_ZN<len><seg>...17h<hash>E` -> `a::b::c`; others unchanged."""
    m = re.match(r"_?_ZN(.*)E$", name)
    if not m:
        return re.sub(r"::h[0-9a-f]{16}$", "", name)
    body, out, i = m.group(1), [], 0
    while i < len(body):
        j = i
        while j < len(body) and body[j].isdigit():
            j += 1
        if j == i:
            break
        n = int(body[i:j])
        seg = body[j:j + n]
        i = j + n
        if re.fullmatch(r"h[0-9a-f]{16}", seg):
            continue
        out.append(seg.replace("$LT$", "<").replace("$GT$", ">").replace("$u20$", " ")
                   .replace("$C$", ",").replace("$RF$", "&").replace("..", "::"))
    return "::".join(out) or name


ordered = sorted(funcs.items())
for k, (rva, (name, size)) in enumerate(ordered):
    if size is None:
        size = (ordered[k + 1][0] - rva) if k + 1 < len(ordered) else 1
    print(f"{rva:x} {size} {demangle(name)}")
