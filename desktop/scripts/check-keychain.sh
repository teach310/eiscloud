#!/bin/bash
# キーチェーンの試験。窓が要る場面では、窓を出さずに失敗させる（-25293）。触るのは試験用の1件だけ
set -uo pipefail
. "$(dirname "$0")/env.sh"
here="$trial/keychain"
mkdir -p "$here"
for tag in one two; do
  EISDRIVE_BUILD_TAG=$tag "$desktop/scripts/bundle.sh" web "$here/$tag" | grep CDHash
done
app="$here/EisdriveTrial-web.app"
bin="$app/Contents/MacOS/eisdrive-trial"
put() { rm -rf "$app"; cp -R "$here/$1/EisdriveTrial-web.app" "$app"; }
try() { printf '%s: ' "$1"; "$bin" tool keychain "$1"; }
echo "== 1つめのビルド"; put one
try delete; try set; for _ in 1 2 3; do try get; done
echo "== 作り直した2つめのビルドに置き換える"; put two
for _ in 1 2 3; do try get; done
echo "上書きしてから読む"; try set; try get
echo "== 1つめに戻す"; put one; try get
echo "== 2つめで消して作り直す"; put two; try delete; try set; try get
echo "== 1つめに戻して読む"; put one; try get; try delete; try get
echo "== macOS に付いている security に任せる（値は引数に出さず、標準入力で渡す）"
name=dev.eisdrive.trial.by-security
echo "add-generic-password -U -s $name -a trial-only -w eisdrive-trial-dummy-value" | security -i && echo 書けた
for _ in 1 2 3; do
  [ "$(security find-generic-password -s $name -a trial-only -w 2>/dev/null)" = eisdrive-trial-dummy-value ] && echo 読めた
done
security delete-generic-password -s $name -a trial-only >/dev/null 2>&1 && echo 消した
