#!/usr/bin/env python3
"""What a Windows crash dump says, with the layer's own functions named.

    scripts/kai-dump.py <file.dmp> [--pdb victory.pdb] [--exe victory.exe]

Reads the exception (which thread, reading or writing, what address), finds the
module the faulting instruction is in, and walks the crashing thread's stack for
return addresses. Anything in the layer's own executable is resolved to a Rust
function name through its program database, so "offset 0x192340 in victory.exe"
becomes the call that was waiting on the title when it died.

The names are only right for the build whose database you point it at: the
program database and the executable carry matching identifiers and this says so
plainly when they do not match, rather than printing confident nonsense.
"""
import os
import re
import struct
import subprocess
import sys

PDBUTIL = None
for cand in ("/usr/lib/llvm/23/bin/llvm-pdbutil", "/usr/lib/llvm/22/bin/llvm-pdbutil"):
    if os.path.exists(cand):
        PDBUTIL = cand
        break
if PDBUTIL is None:
    from shutil import which
    PDBUTIL = which("llvm-pdbutil")


def pe_sections(path):
    """(name, rva, size) per section, in image order - section 1 first."""
    with open(path, "rb") as f:
        head = f.read(0x1000)
    pe = struct.unpack_from("<I", head, 0x3C)[0]
    nsec = struct.unpack_from("<H", head, pe + 6)[0]
    optsize = struct.unpack_from("<H", head, pe + 20)[0]
    tab = pe + 24 + optsize
    out = []
    for i in range(nsec):
        e = tab + i * 40
        name = head[e:e + 8].rstrip(b"\0").decode("latin1")
        vsz, va, rawsz, praw = struct.unpack_from("<IIII", head, e + 8)
        out.append((name, va, max(vsz, rawsz), praw))
    return out


def codeview_id(path):
    """The (guid, age) the executable and its database share, from the exe."""
    with open(path, "rb") as f:
        head = f.read(0x1000)
        pe = struct.unpack_from("<I", head, 0x3C)[0]
        f.seek(pe)
        coff = f.read(24)
        nsec = struct.unpack_from("<H", coff, 6)[0]
        optsize = struct.unpack_from("<H", coff, 20)[0]
        f.seek(pe + 24)
        opt = f.read(optsize)
        magic = struct.unpack_from("<H", opt, 0)[0]
        dirs = opt[(112 if magic == 0x20B else 96):]
        f.seek(pe + 24 + optsize)
        sectab = f.read(40 * nsec)

        def off(rva):
            for i in range(nsec):
                e = i * 40
                vsz, va, rawsz, praw = struct.unpack_from("<IIII", sectab, e + 8)
                if va <= rva < va + max(vsz, rawsz):
                    return praw + (rva - va)
            return None

        do = off(struct.unpack_from("<I", dirs, 6 * 8)[0])  # debug directory
        if do is None:
            return None
        f.seek(do)
        ddir = f.read(28 * 8)
        for i in range(8):
            e = i * 28
            t = struct.unpack_from("<I", ddir, e + 12)[0]
            size = struct.unpack_from("<I", ddir, e + 16)[0]
            rva2 = struct.unpack_from("<I", ddir, e + 20)[0]
            ptr = struct.unpack_from("<I", ddir, e + 24)[0]
            if t == 2 and size > 24:  # CodeView
                co = ptr or off(rva2)
                if co is None:
                    continue
                f.seek(co)
                cv = f.read(24)
                h = cv[4:20].hex()
                # The executable stores the first three groups byte-reversed;
                # the database prints them the other way round.
                h = (h[6:8] + h[4:6] + h[2:4] + h[0:2] + h[10:12] + h[8:10]
                     + h[14:16] + h[12:14] + h[16:])
                return (h, struct.unpack_from("<I", cv, 20)[0])
    return None


def pdb_symbols(pdb):
    """[(start_rva, end_rva, name)] for every function the database knows."""
    txt = subprocess.run([PDBUTIL, "dump", "-symbols", pdb],
                         capture_output=True, text=True, errors="replace").stdout
    funcs, name, addr = [], None, None
    for line in txt.splitlines():
        if "S_GPROC32" in line or "S_LPROC32" in line:
            m = re.search(r"`(.+?)`\s*$", line)
            name = m.group(1) if m else "?"
            addr = None
        elif name and "addr = " in line:
            m = re.search(r"addr = ([0-9A-Fa-f]{1,4}):([0-9A-Fa-f]{1,8}), code size = (\d+)", line)
            if m:
                sec, o, ln = int(m.group(1), 16), int(m.group(2), 16), int(m.group(3), 10)
                funcs.append((sec, o, max(ln, 1), name))
            name = None
    return funcs


def build_index(pdb, exe):
    secs = pe_sections(exe)
    funcs = []
    for sec, o, ln, name in pdb_symbols(pdb):
        if 1 <= sec <= len(secs):
            base = secs[sec - 1][1]
            funcs.append((base + o, base + o + ln, name))
    funcs.sort()
    return funcs


def lookup(funcs, rva):
    lo, hi = 0, len(funcs) - 1
    while lo <= hi:
        mid = (lo + hi) // 2
        s, e, n = funcs[mid]
        if rva < s:
            hi = mid - 1
        elif rva >= e:
            lo = mid + 1
        else:
            return n, rva - s
    return None, None


def read_dump(path):
    d = open(path, "rb").read()
    n, dir_rva = struct.unpack_from("<II", d, 8)
    S = {}
    for i in range(n):
        t, size, rva = struct.unpack_from("<III", d, dir_rva + i * 12)
        S[t] = (size, rva)
    # exception stream (6): ThreadId, _, ExceptionRecord{code, flags, address, nparams, params[]}
    exc = None
    if 6 in S:
        _, rva = S[6]
        tid = struct.unpack_from("<I", d, rva)[0]
        # MINIDUMP_EXCEPTION inside the stream: code, flags, record, address,
        # number of parameters, alignment, then the parameters themselves.
        code = struct.unpack_from("<I", d, rva + 8)[0]
        addr = struct.unpack_from("<Q", d, rva + 24)[0]
        npar = struct.unpack_from("<I", d, rva + 32)[0]
        params = struct.unpack_from("<" + "Q" * min(npar, 3), d, rva + 40)
        exc = (tid, code, addr, params)
    mods = []
    if 4 in S:
        _, mrva = S[4]
        cnt = struct.unpack_from("<I", d, mrva)[0]
        for m in range(cnt):
            e = mrva + 4 + m * 108
            base, size = struct.unpack_from("<QQ", d, e)[:2]
            nr = struct.unpack_from("<I", d, e + 20)[0]
            ln = struct.unpack_from("<I", d, nr)[0]
            nm = d[nr + 4:nr + 4 + ln].decode("utf-16-le", "replace").split("\\")[-1]
            if size < (1 << 31):
                mods.append((base, base + size, nm))
    threads = {}
    if 3 in S:
        _, trva = S[3]
        tn = struct.unpack_from("<I", d, trva)[0]
        for k in range(tn):
            e = trva + 4 + k * 48
            tid = struct.unpack_from("<I", d, e)[0]
            st_start, dsize, srva = struct.unpack_from("<QII", d, e + 24)
            csize, crva = struct.unpack_from("<II", d, e + 40)
            threads[tid] = (st_start, dsize, srva, crva)
    return d, exc, mods, threads


def main():
    argv = sys.argv[1:]
    args, opts = [], {}
    i = 0
    while i < len(argv):
        a = argv[i]
        if a.startswith("--") and "=" in a:
            k, v = a[2:].split("=", 1)
            opts[k] = v
        elif a.startswith("--"):
            k = a[2:]
            if i + 1 < len(argv) and not argv[i + 1].startswith("--"):
                opts[k] = argv[i + 1]
                i += 1
            else:
                opts[k] = "1"
        else:
            args.append(a)
        i += 1
    if not args:
        print(__doc__)
        return 2
    d, exc, mods, threads = read_dump(args[0])
    if not exc:
        print("no exception stream in this dump")
        return 1
    tid, code, addr, params = exc
    # ExceptionInformation[0] is a small enum, not a bitmask: 0 reading, 1
    # writing, 8 executing (a DEP fault). Testing bit 1 of it calls every write a
    # read - found 2026-11-29 against a dump whose faulting bytes are
    # `mov dword ptr [0x0], 0x4D8BD421`, a store, printed as a read.
    access = {0: "reading", 1: "writing", 8: "executing"}.get(params[0]) if params else None
    target = params[1] if len(params) > 1 else 0
    said = f"({access} 0x{target:X})" if access else f"(access kind {params[0] if params else '?'})"
    print(f"exception 0x{code:08X} {said} on thread {tid}")

    def where(a):
        for b, e, nm in mods:
            if b <= a < e:
                return nm, a - b
        return None, None

    nm, off = where(addr)
    print(f"faulting instruction: {nm} + 0x{off:X}" if nm else f"faulting instruction: 0x{addr:X} (no module)")

    exe = opts.get("exe")
    pdb = opts.get("pdb")
    funcs = None
    if pdb and exe:
        if not PDBUTIL:
            print("llvm-pdbutil not found; cannot read the database")
        else:
            funcs = build_index(pdb, exe)
            print(f"{len(funcs)} functions indexed from {os.path.basename(pdb)}")
            a, b = codeview_id(exe), None
            out = subprocess.run([PDBUTIL, "dump", "-summary", pdb], capture_output=True, text=True).stdout
            g = re.search(r"GUID:\s*\{?([0-9A-Fa-f-]+)\}?", out, re.I)
            ag = re.search(r"Age:\s*(\d+)", out, re.I)
            if g and ag and a:
                b = (g.group(1).replace("-", "").lower(), int(ag.group(1)))
                print("database matches this executable" if a[0] == b[0]
                      else "WARNING: database is from a DIFFERENT BUILD - names below are wrong")
            else:
                print("WARNING: cannot check that the database belongs to this executable")

    def sym(a, modnm, o):
        if funcs and modnm and modnm.lower() == os.path.basename(exe).lower():
            n, d2 = lookup(funcs, o)
            if n:
                return f"{n}  (+0x{d2:X})"
        return f"+0x{o:X}"

    st = threads.get(tid)
    if not st:
        return 0
    st_start, dsize, srva, crva = st
    rip = struct.unpack_from("<Q", d, crva + 0xF8)[0]
    print(f"stack 0x{st_start:X} ({dsize} bytes), instruction pointer 0x{rip:X}")
    seen, depth = [], 0
    blob = d[srva:srva + min(dsize, 1 << 20)]
    for o in range(0, len(blob) - 8, 8):
        v = struct.unpack_from("<Q", blob, o)[0]
        mn, mo = where(v)
        if not mn or mn in ("ntdll.dll", "kernelbase.dll", "kernel32.dll"):
            continue
        line = f"   {mn[:26]:<26} {sym(v, mn, mo)}"
        if seen and seen[-1] == line:
            continue
        seen.append(line)
        depth += 1
        if depth >= 14:
            break
    print("\n".join(seen))
    return 0


if __name__ == "__main__":
    sys.exit(main())
