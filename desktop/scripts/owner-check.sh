#!/bin/bash
# オーナーの操作が要る確認。手順は desktop/REPORT.md の「オーナーにお願いすること」
# 使い方: owner-check.sh <prepare|measure|sleep-result|keychain|login-on|login-result|clean>
set -uo pipefail
. "$(dirname "$0")/env.sh"
slint="$trial/app/EisdriveTrial-slint.app"
web="$trial/app/EisdriveTrial-web.app"
new="$trial/app/new/EisdriveTrial-web.app"
exe=Contents/MacOS/eisdrive-trial
label=dev.eisdrive.trial.agent
plist="$HOME/Library/LaunchAgents/$label.plist"
mark="$trial/.eisdrive-trial-made-by-script"

stop() { pkill -f "$trial/app/.*/$exe" 2>/dev/null; pkill -f "$desktop/target/bundle/.*/$exe" 2>/dev/null; sleep 1; }

case "${1:-}" in
prepare)
  [ -e "$trial" ] && { echo "~/eisdrive-trial がもうあります。前の分なら clean を先に"; exit 1; }
  mkdir "$trial" && touch "$mark"
  mkdir -p "$trial/watched" "$trial/app/new"
  echo "作っています（数分かかることがあります）…"
  "$desktop/scripts/bundle.sh" slint "$trial/app" >/dev/null || exit 1
  "$desktop/scripts/bundle.sh" web "$trial/app" >/dev/null || exit 1
  EISDRIVE_BUILD_TAG=new "$desktop/scripts/bundle.sh" web "$trial/app/new" >/dev/null || exit 1
  name="eisdrive-trial-$(date +%Y%m%d%H%M%S).txt"
  echo "試験用。消してよい" > "$trial/watched/$name"
  "$web/$exe" tool trash "$trial/watched/$name" >/dev/null && echo "$name" > "$trial/trashed"
  nohup "$web/$exe" tool soak 7200 >/dev/null 2>&1 &
  open "$slint"; sleep 1; open "$web"
  echo "できました。メニューバーに同じ形のアイコンが2つ出ます。ゴミ箱には $name を入れました" ;;
measure)
  stop
  "$desktop/scripts/bundle.sh" slint >/dev/null; "$desktop/scripts/bundle.sh" web >/dev/null
  for k in slint web; do for m in same separate; do python3 "$desktop/scripts/measure.py" $k $m 1; done; done
  nohup "$web/$exe" tool soak 7200 >/dev/null 2>&1 & ;;
sleep-result) tail -3 "$trial/state/soak.txt" ;;
keychain)
  "$web/$exe" tool keychain delete >/dev/null
  echo "前のビルドで書く: $("$web/$exe" tool keychain set)"
  echo "新しいビルドで読む（ここで許可の窓が出るはず）"
  "$new/$exe" tool keychain-ask get
  echo "もう一度読む"; "$new/$exe" tool keychain-ask get
  "$web/$exe" tool keychain delete ;;
login-on)
  stop
  echo "LaunchAgent（Slint 版）: $("$slint/$exe" tool autostart agent on)"
  echo "ログイン時に開く（WebView 版）: $("$web/$exe" tool autostart login on)" ;;
login-result)
  for app in slint web; do
    pid=$(pgrep -f "$trial/app/EisdriveTrial-$app.app/$exe" | head -1)
    if [ -n "$pid" ]; then echo "$app: 動いている（始まった時刻 $(ps -o lstart= -p "$pid")）"; else echo "$app: 動いていない"; fi
  done
  "$web/$exe" tool autostart login status ;;
clean)
  [ -e "$mark" ] || { echo "このスクリプトが作った ~/eisdrive-trial ではないので、何もしません"; exit 1; }
  launchctl bootout "gui/$UID/$label" 2>/dev/null
  "$slint/$exe" tool autostart agent off >/dev/null
  "$web/$exe" tool autostart login off
  "$web/$exe" tool keychain delete >/dev/null
  stop
  if [ -s "$trial/trashed" ]; then rm -f "$HOME/.Trash/$(cat "$trial/trashed")"; fi
  left="$(cat "$trial/trashed" 2>/dev/null)"
  rm -rf "$trial"
  [ -e "$trial" ] || [ -e "$plist" ] || { [ -n "$left" ] && [ -e "$HOME/.Trash/$left" ]; } && echo "残っているものがあります" || echo "片づきました" ;;
*) sed -n '2,3p' "$0" ;;
esac
