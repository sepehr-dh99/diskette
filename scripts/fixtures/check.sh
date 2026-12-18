#!/usr/bin/env bash
# Builds the acceptance fixture trees in a temporary folder and checks the
# scanner's numbers against known answers (SCAN-01, SCAN-05, SCAN-06,
# ACCT-02, ACCT-03, ACCT-04). Run on macOS (APFS) for the clone checks.
set -uo pipefail
cd "$(dirname "$0")/../.."
. scripts/env.sh
BIN=target/release/diskette
[[ -x $BIN ]] || cargo build --release -p diskette-cli

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/diskette-fixtures.XXXXXX")
cleanup() { chmod -R u+rwx "$ROOT" 2>/dev/null; rm -rf "$ROOT"; }
trap cleanup EXIT
MB=1048576
pass=0
fail=0

ok()   { echo "PASS  $1"; pass=$((pass + 1)); }
bad()  { echo "FAIL  $1"; fail=$((fail + 1)); }
# near NAME GOT WANT PERCENT
near() {
  if awk -v g="$2" -v w="$3" -v p="$4" 'BEGIN { d = g - w; if (d < 0) d = -d; exit !(d <= w * p / 100 || d <= 1048576) }'; then
    ok "$1: $2 ~ $3"
  else
    bad "$1: got $2, want $3 (±$4%)"
  fi
}
total() { "$BIN" total "$1"; }   # prints: alloc shared logical locked

echo "fixtures in $ROOT"

# F-basic: nested folders, sizes 0 B to ~50 KB, plus a few big files
B="$ROOT/basic"
for i in $(seq 1 40); do
  d="$B/d$i/inner"
  mkdir -p "$d"
  for j in $(seq 1 25); do head -c $(( (i * 997 + j * 131) % 50000 )) /dev/zero > "$d/f$j"; done
done
head -c $((3 * MB)) /dev/urandom > "$B/big.bin"
read -r alloc _ _ _ <<<"$(total "$B")"
du_bytes=$(( $(du -sk "$B" | cut -f1) * 1024 ))
near "SCAN-01 basic tree matches du -sk" "$alloc" "$du_bytes" 1

# F-sparse: 8 GB logical, 200 MB written
S="$ROOT/sparse"
mkdir -p "$S"
dd if=/dev/zero of="$S/vm.raw" bs=1m count=0 seek=8192 2>/dev/null
dd if=/dev/urandom of="$S/vm.raw" bs=1m count=200 conv=notrunc 2>/dev/null
read -r alloc _ logical _ <<<"$(total "$S")"
near "ACCT-02 sparse file counts allocated bytes" "$alloc" $((200 * MB)) 5
near "ACCT-02 sparse file logical size" "$logical" $((8192 * MB)) 1

# F-hardlink: one 100 MB file with 4 more links
H="$ROOT/hardlink"
mkdir -p "$H/a" "$H/b"
head -c $((100 * MB)) /dev/urandom > "$H/a/orig"
for k in 1 2 3 4; do ln "$H/a/orig" "$H/b/link$k"; done
read -r alloc _ _ _ <<<"$(total "$H")"
near "ACCT-03 hard links count once" "$alloc" $((100 * MB)) 2

# F-clone: one 200 MB file plus 3 APFS clones, 20 MB rewritten in one clone
C="$ROOT/clone"
mkdir -p "$C"
head -c $((200 * MB)) /dev/urandom > "$C/orig"
for k in 1 2 3; do cp -c "$C/orig" "$C/clone$k"; done
dd if=/dev/urandom of="$C/clone2" bs=1m count=20 conv=notrunc 2>/dev/null
sync
read -r alloc shared _ _ <<<"$(total "$C")"
"$BIN" attrs "$C"
near "ACCT-04 clones: files + shared counted once" "$((alloc + shared))" $((220 * MB)) 5
if (( alloc < 100 * MB )); then ok "ACCT-04 clones are charged private bytes only ($alloc)"; else bad "ACCT-04 clones charged $alloc bytes, expected ~20 MB"; fi

# F-symlink: links out of the tree and a loop
L="$ROOT/symlink"
mkdir -p "$L/real"
head -c 100000 /dev/zero > "$L/real/x"
ln -s /usr "$L/to-usr"
ln -s "$L/loop" "$L/loop" 2>/dev/null || true
read -r alloc _ _ _ <<<"$(total "$L")"
if (( alloc < MB )); then ok "SCAN-05 symlinks not followed ($alloc bytes)"; else bad "SCAN-05 followed a symlink: $alloc bytes"; fi

# F-locked: 3 unreadable folders
K="$ROOT/locked"
for k in 1 2 3; do mkdir -p "$K/locked$k"; echo x > "$K/locked$k/secret"; chmod 000 "$K/locked$k"; done
read -r _ _ _ locked <<<"$(total "$K")"
if [[ "$locked" == "3" ]]; then ok "SCAN-06 3 locked folders reported"; else bad "SCAN-06 locked folders: got $locked, want 3"; fi

# Same totals with 1 thread and many (PERF-13 correctness)
a1=$("$BIN" scan "$B" --threads 1 | awk '/^allocated/ { gsub(/[()]/, "", $4); print $4 }')
a8=$("$BIN" scan "$B" --threads 8 | awk '/^allocated/ { gsub(/[()]/, "", $4); print $4 }')
if [[ -n "$a1" && "$a1" == "$a8" ]]; then ok "PERF-13 1 thread and 8 threads agree ($a1)"; else bad "PERF-13 1 thread $a1 vs 8 threads $a8"; fi

echo
echo "$pass passed, $fail failed"
(( fail == 0 ))
