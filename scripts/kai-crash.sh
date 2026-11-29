#!/usr/bin/env bash
# What the newest crash dump says, and whether we can name the functions in it.
#
#   scripts/kai-crash.sh            newest dump
#   scripts/kai-crash.sh <file.dmp> a particular one
#
# A dump only means something next to the binary that crashed. A minidump carries
# no debug records (Wine writes none), so the check is the image size the loader
# recorded for victory.exe against the file on disk. Different size: the dump is
# from another build and any function name read off it would be invented.
set -euo pipefail

GAME=${GAME:-/Data/Scarlet/game/victory.exe}
DIST=${DIST:-/Data/Scarlet/kai/dist}
PFX=${PFX:-/Data/Scarlet/prefix/drive_c/users/kaida/AppData/Local/victory}

dump=${1:-$(ls -t "$PFX"/data/*/temp/*.dmp 2>/dev/null | head -1)}
[ -n "$dump" ] || { echo "no dump under $PFX/data/*/temp/"; exit 1; }
echo "dump: $dump"
echo "      written $(date -r "$dump" '+%H:%M:%S')  $(stat -c %s "$dump") bytes"

size=$(python3 - "$dump" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()
n = struct.unpack_from('<I', d, 8)[0]
off = struct.unpack_from('<I', d, 12)[0]
mod = None
for _ in range(n):
    st, sz, rva = struct.unpack_from('<III', d, off); off += 12
    if st == 4: mod = (sz, rva)
if mod is None: sys.exit("this dump has no module list")
cnt = struct.unpack_from('<I', d, mod[1])[0]
stride = (mod[0] - 4) // cnt if cnt else 0
for i in range(cnt):
    m = mod[1] + 4 + i*stride
    base, img, ck, ts, name_rva = struct.unpack_from('<QIIII', d, m)
    nl = struct.unpack_from('<I', d, name_rva)[0]
    nm = d[name_rva+4:name_rva+4+nl].decode('utf-16-le', 'replace').split('\\')[-1]
    if nm.lower() == 'victory.exe':
        print(img); sys.exit(0)
sys.exit("victory.exe is not in this dump's module list")
PY
)
echo "      victory.exe was $size bytes mapped"

disk=$(python3 - "$GAME" <<'PY'
import struct, sys
e = open(sys.argv[1], 'rb').read()
pe = struct.unpack_from('<I', e, 0x3C)[0]
print(struct.unpack_from('<I', e, pe + 24 + 56)[0])
PY
)

# Which build the size belongs to, if any of ours.
owner=$(python3 - "$size" "$DIST" <<'PY'
import glob, os, struct, sys
want, dist = int(sys.argv[1]), sys.argv[2]
found = []
for f in glob.glob(os.path.join(dist, 'kai-vc-*', 'victory.exe')):
    e = open(f, 'rb').read()
    pe = struct.unpack_from('<I', e, 0x3C)[0]
    if struct.unpack_from('<I', e, pe + 24 + 56)[0] == want:
        found.append(os.path.basename(os.path.dirname(f)))
print(' '.join(sorted(set(found))))
PY
)

if [ -n "$owner" ]; then
  echo "      that is $owner - the database for it exists, so frames can be named."
  pdb="$DIST/pdb/victory-$(echo "$owner" | awk '{print $1}' | sed 's/^kai-vc-//').pdb"
  [ -f "$pdb" ] && { echo; exec python3 "$(dirname "$0")/kai-dump.py" "$dump" --pdb "$pdb"; }
elif [ "$size" = "$disk" ]; then
  echo "      matches the file in $GAME, though no dist build was listed with that size."
  echo; exec python3 "$(dirname "$0")/kai-dump.py" "$dump" --pdb "$(ls -t "$DIST"/pdb/*.pdb | head -1)"
else
  echo "      NOT the build now installed ($GAME is $disk bytes mapped)."
  echo "      No build under $DIST has that size either, so this crash came from a"
  echo "      victory.exe that is not here. Offsets in it name nothing; anything"
  echo "      printed from it would be guesswork."
  echo
  echo "      The dump is still worth what it says without symbols:"
  exec python3 "$(dirname "$0")/kai-dump.py" "$dump" 2>/dev/null || true
fi
