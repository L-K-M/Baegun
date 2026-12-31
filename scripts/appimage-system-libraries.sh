#!/usr/bin/env bash
# appimage-system-libraries.sh: takes the libraries out of an AppImage that
# have to come from the system.
#
# Usage: scripts/appimage-system-libraries.sh FILE.AppImage
#
# Older linuxdeploy releases bundled libwayland-client. Where the system's
# Mesa is newer than that copy, as on Fedora 45, the web view fails with
# "Could not create default EGL display" and the window stays empty. Newer
# releases already exclude it, making the repack a no-op. AppImage lists it
# among the libraries not to bundle:
# https://github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist
#
# Needs squashfs-tools and binutils. Repacking invalidates a signature, so sign afterwards.
set -euo pipefail

SYSTEM_LIBRARIES=(libwayland-client.so.0)

die() { echo "error: $*" >&2; exit 1; }

[ $# -eq 1 ] || { echo "usage: ${0##*/} FILE.AppImage" >&2; exit 2; }
appimage="$(realpath "$1")"
[ -f "$appimage" ] || die "$appimage does not exist"
# Artifact downloads do not preserve the executable bit. The AppImage must
# also be runnable when it already excludes every system library.
chmod 755 "$appimage"
command -v mksquashfs >/dev/null || die "install squashfs-tools"
command -v unsquashfs >/dev/null || die "install squashfs-tools"
command -v readelf >/dev/null || die "install binutils"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# An AppImage is a small program, the runtime, with a file system after it.
# The section headers are the last part of the program.
offset="$(LC_ALL=C readelf --file-header "$appimage" | awk '
  /Start of section headers:/ { start = $5 }
  /Size of section headers:/ { size = $5 }
  /Number of section headers:/ { count = $5 }
  END { print start + size * count }')"
params="$(unsquashfs -s -o "$offset" "$appimage")"
compression="$(sed -n 's/^Compression \([a-z0-9]*\).*/\1/p' <<<"$params")"
block="$(sed -n 's/^Block size \([0-9]*\).*/\1/p' <<<"$params")"
[ -n "$compression" ] && [ -n "$block" ] || die "cannot read the file system of $appimage"

unsquashfs -n -no-xattrs -o "$offset" -d "$work/root" "$appimage" >/dev/null
removed_any=0
for library in "${SYSTEM_LIBRARIES[@]}"; do
  removed="$(find "$work/root" -name "$library" -print -delete)"
  if [[ -n "$removed" ]]; then
    while IFS= read -r file; do printf 'removed %s\n' "${file#"$work/root/"}"; done <<<"$removed"
    removed_any=1
  fi
done
((removed_any)) || {
  echo "no bundled system libraries in ${appimage##*/}; left unchanged"
  exit 0
}
mksquashfs "$work/root" "$work/files" -root-owned -noappend -no-xattrs -no-progress \
  -comp "$compression" -b "$block" >/dev/null

head -c "$offset" "$appimage" >"$work/new"
cat "$work/files" >>"$work/new"
chmod 755 "$work/new"
mv "$work/new" "$appimage"
echo "repacked ${appimage##*/}"
