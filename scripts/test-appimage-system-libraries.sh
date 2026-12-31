#!/usr/bin/env bash
set -euo pipefail
# Exercise the AppImage repacker without building Baegun or needing squashfs-tools.
# Usage: scripts/test-appimage-system-libraries.sh

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly SCRIPT="$ROOT/scripts/appimage-system-libraries.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/baegun-appimage-test.XXXXXX")"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/bin"
cat >"$work/bin/readelf" <<'EOF'
#!/usr/bin/env bash
printf 'Start of section headers: 64\nSize of section headers: 0\nNumber of section headers: 0\n'
EOF

cat >"$work/bin/unsquashfs" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ ${1:-} == -s ]]; then
  printf 'Compression gzip\nBlock size 131072\n'
  exit
fi
destination=
while (($#)); do
  if [[ $1 == -d ]]; then destination=$2; shift; fi
  shift
done
mkdir -p "$destination/usr/lib"
touch "$destination/AppRun"
if [[ ${TEST_HAS_WAYLAND:-0} == 1 ]]; then
  touch "$destination/usr/lib/libwayland-client.so.0"
fi
EOF

cat >"$work/bin/mksquashfs" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'repacked\n' >>"$TEST_REPACK_LOG"
printf 'repacked filesystem' >"$2"
EOF
chmod +x "$work/bin/"*

export PATH="$work/bin:$PATH"
export TEST_REPACK_LOG="$work/repacks"

fail() { echo "test-appimage-system-libraries.sh: $*" >&2; exit 1; }

printf '%064d' 0 >"$work/original.AppImage"

# Current Tauri bundles already exclude the system library. That is success,
# not a reason to fail CI, and the AppImage must remain byte-for-byte intact.
cp "$work/original.AppImage" "$work/already-excluded.AppImage"
TEST_HAS_WAYLAND=0 "$SCRIPT" "$work/already-excluded.AppImage" >"$work/output"
cmp -s "$work/original.AppImage" "$work/already-excluded.AppImage" || fail "changed an already-excluded AppImage"
[[ -x $work/already-excluded.AppImage ]] || fail "left an already-excluded AppImage non-executable"
[[ ! -e $TEST_REPACK_LOG ]] || fail "repacked an already-excluded AppImage"
grep -q 'left unchanged' "$work/output" || fail "did not report the no-op"

# Older bundles still need the library removed and their filesystem repacked.
cp "$work/original.AppImage" "$work/bundled.AppImage"
TEST_HAS_WAYLAND=1 "$SCRIPT" "$work/bundled.AppImage" >"$work/output"
grep -q 'removed .*libwayland-client.so.0' "$work/output" || fail "did not report the removed library"
[[ $(wc -l <"$TEST_REPACK_LOG") -eq 1 ]] || fail "did not repack exactly once"

# Running the post-processing step again is also a no-op, not a second repack.
before="$(shasum -a 256 "$work/bundled.AppImage")"
TEST_HAS_WAYLAND=0 "$SCRIPT" "$work/bundled.AppImage" >"$work/output"
[[ "$before" == "$(shasum -a 256 "$work/bundled.AppImage")" ]] || fail "changed an AppImage on its second pass"
[[ $(wc -l <"$TEST_REPACK_LOG") -eq 1 ]] || fail "repacked an AppImage on its second pass"

echo "AppImage library repacking tests passed"
