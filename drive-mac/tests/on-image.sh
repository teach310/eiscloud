#!/bin/sh
# ゴミ箱の試験を、作った小さなディスクイメージの中だけで動かす。本人のゴミ箱には触らない。終わったら、外して消す
set -eu
cd "$(dirname "$0")/../.."
cargo test -p eisdrive-mac --test trash -j2 --no-run

work=$(mktemp -d "${TMPDIR:-/tmp}/eisdrive-image.XXXXXX")
mnt="$work/mnt"
cleanup() {
    if [ -d "$mnt" ] && [ "$(stat -f %d "$mnt")" != "$(stat -f %d "$work")" ]; then
        hdiutil detach -quiet "$mnt" || hdiutil detach -quiet -force "$mnt"
    fi
    rmdir "$mnt" 2>/dev/null || true
    rm -f "$work/image.dmg"
    rmdir "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

mkdir "$mnt"
hdiutil create -quiet -size 100m -fs APFS -volname eisdrive-test "$work/image.dmg"
hdiutil attach -quiet -nobrowse -mountpoint "$mnt" "$work/image.dmg"
EISDRIVE_TRASH_IMAGE=1 TMPDIR="$mnt" cargo test -p eisdrive-mac --test trash -j2 -- --ignored
