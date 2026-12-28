#!/bin/bash
# 自動起動の試験。ログアウトはせず、macOS がログインのときにすることを launchctl で起こして見る
set -uo pipefail
. "$(dirname "$0")/env.sh"
here="$trial/autostart"
mkdir -p "$here"
for tag in one two; do
  EISDRIVE_BUILD_TAG=$tag "$desktop/scripts/bundle.sh" web "$here/$tag" | grep CDHash
done
app="$here/EisdriveTrial-web.app"
bin="$app/Contents/MacOS/eisdrive-trial"
label=dev.eisdrive.trial.agent
plist="$HOME/Library/LaunchAgents/$label.plist"
put() { rm -rf "$app"; cp -R "$here/$1/EisdriveTrial-web.app" "$app"; }
state() { launchctl print "gui/$UID/$label" 2>&1 | grep -E '^	(state|pid|last exit code|runs) =|Could not find'; }
[ -e "$plist" ] && { echo "前の登録が残っている"; exit 1; }
put one
echo "== 方法1：LaunchAgent"
"$bin" tool autostart agent on
plutil -lint "$plist" | sed "s|$HOME|~|"
launchctl bootstrap "gui/$UID" "$plist"; sleep 2; state
echo "-- 作り直したものに置き換えて、起動し直す"
put two; launchctl kickstart -k "gui/$UID/$label"; sleep 2; state; "$bin" tool build
echo "-- やめる"
launchctl bootout "gui/$UID/$label"; sleep 1; "$bin" tool autostart agent off; state
echo "== 方法2：ログイン時に開く（SMAppService）"
put one
"$bin" tool autostart login status; "$bin" tool autostart login on
echo "-- 作り直したものに置き換える"
put two; "$bin" tool autostart login status
echo "-- 登録し直す"; "$bin" tool autostart login on
echo "-- やめる"; "$bin" tool autostart login off
pgrep -fl "$here" || echo "動いているものはない"
