#!/bin/sh
# Eisdrive.app を作る。作った Mac だけで使う形（ad-hoc の署名）。公証も配布もしない。
# できる場所は target/Eisdrive.app（CARGO_TARGET_DIR があれば、その中）。
set -eu

[ "$(uname)" = Darwin ] || { echo "Mac で実行してください" >&2; exit 1; }
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
target=${CARGO_TARGET_DIR:-target}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' drive-desktop/Cargo.toml)
[ -n "$version" ] || { echo "drive-desktop/Cargo.toml から版が読めません" >&2; exit 1; }

# 実行ファイルに、本人のホームの道を残さない
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=~" cargo build --release --locked -p eisdrive-desktop
binary=$target/release/eisdrive
# パイプでつなぐと strings の失敗が隠れるので、いったん書き出す
list=$target/eisdrive.strings
strings "$binary" >"$list" || { rm -f "$list"; echo "strings が失敗したので、ホームの道を確認できません" >&2; exit 1; }
found=0
grep -qF "$HOME/" "$list" || found=$?
rm -f "$list"
case $found in
0) echo "実行ファイルに、ホームの道が残っています" >&2; exit 1 ;;
1) ;;
*) echo "ホームの道を確認できません" >&2; exit 1 ;;
esac

new=$target/Eisdrive.app.new
rm -rf "$new"
mkdir -p "$new/Contents/MacOS"
cp "$binary" "$new/Contents/MacOS/eisdrive"

# アイコン。元の絵（drive-desktop/icon.png）を、大きさごとに縮めて1つにまとめる
mkdir "$new/Contents/Resources"
iconset=$target/Eisdrive.iconset
rm -rf "$iconset"
mkdir "$iconset"
# 16x16 と 32x32 の 1x は入れない（macOS 26 で、小さいサイズに灰色の枠が付く）
for size in 16 32 128 256 512; do
	for scale in 1 2; do
		[ $scale = 1 ] && [ $size -le 32 ] && continue
		suffix=
		[ $scale = 1 ] || suffix=@2x
		out=$iconset/icon_${size}x$size$suffix.png
		sips -z $((size * scale)) $((size * scale)) drive-desktop/icon.png --out "$out" >/dev/null
		# sips は、失敗しても 0 で終わることがある
		[ -s "$out" ] || { echo "アイコンを作れません: $out" >&2; exit 1; }
	done
done
iconutil -c icns -o "$new/Contents/Resources/Eisdrive.icns" "$iconset"
rm -rf "$iconset"
# バンドル ID は、drive-desktop/src/login.rs の LABEL と同じ
cat >"$new/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>local.eisdrive</string>
	<key>CFBundleName</key>
	<string>Eisdrive</string>
	<key>CFBundleDisplayName</key>
	<string>Eisdrive</string>
	<key>CFBundleExecutable</key>
	<string>eisdrive</string>
	<key>CFBundleIconFile</key>
	<string>Eisdrive</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
	<key>LSUIElement</key>
	<true/>
</dict>
</plist>
PLIST
plutil -lint -s "$new/Contents/Info.plist"
codesign --force --sign - "$new"
codesign --verify --strict "$new"

rm -rf "$target/Eisdrive.app"
mv "$new" "$target/Eisdrive.app"
echo "作りました: $target/Eisdrive.app"
