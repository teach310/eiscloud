#!/bin/bash
# deploy/README.md の手順で、本当に置いて動かす。機械に利用者やユニットを足すので、使い捨ての機械（CI）だけで動かす
set -Eeuo pipefail
# 手元で環境変数を付けたときと、自分の機械を CI の実行役にしたときにも、動かさない
if [ "${GITHUB_ACTIONS:-}" != true ] || [ "${RUNNER_ENVIRONMENT:-}" != github-hosted ] || id eiscloud >/dev/null 2>&1 || [ -e /var/lib/eiscloud ] || [ -e /etc/eiscloud ]; then
  echo 'CI の使い捨ての機械のほかでは動かしません' >&2
  exit 2
fi
cd "$(dirname "$0")/.."
# 控え（03:30）と見張り（09:00）の timer は Persistent なので、試験の途中でその時刻をまたぐと、始め直したときにすぐ動き、
# 通知の順が変わる。timer を入れる前に、いまが 12 時台になる時間帯に替える（使い捨ての機械なので戻さない）。Etc/GMT の符号は、ずれと逆
h=$(date -u +%H)
off=$((12 - 10#$h))
if [ $off -gt 0 ]; then zone=Etc/GMT-$off; elif [ $off -lt 0 ]; then zone=Etc/GMT+$((-off)); else zone=Etc/UTC; fi
sudo timedatectl set-timezone "$zone"
# 計算の間に時をまたいだら、13 時になる
case $(date +%H) in 12 | 13) ;; *) echo "12 時台にならない: $zone $(date)"; exit 1 ;; esac
BUILT=${1:?実行ファイル}
URL=http://127.0.0.9:8787/v1/sync
TO=/mnt/eiscloud-backup
SHARE=/srv/other-machine
MODE=/etc/eiscloud-mode
trap 'echo "失敗: $BASH_LINENO $LINENO: $BASH_COMMAND"; sudo journalctl --no-pager -n 80 -u "eiscloud*"' ERR

say() { echo "== $*"; }
no() { if "$@"; then echo "成功してはいけない: $*"; false; fi; }
same() { [ "$1" = "$2" ] || { echo "違う: [$1] [$2]"; false; }; }
eis() { sudo -u eiscloud env EISCLOUD_DB=/var/lib/eiscloud/eiscloud.db EISCLOUD_BACKUP_KEY=/etc/eiscloud/key/backup.key /usr/local/bin/eiscloud "$@"; }
answers() { same "$(curl -s --retry 20 --retry-delay 1 --retry-connrefused -X POST $URL)" '{"error":"unauthorized"}'; }
# いま動いている版を残す。動いていなければ、何も写さない
keep() { curl -s -m 5 -X POST $URL | grep -q unauthorized && sudo install -m 755 "/proc/$(systemctl show -P MainPID eiscloud)/exe" /usr/local/bin/eiscloud.good; }
units() {
  sudo install -D -m 755 deploy/eiscloud-backup /usr/local/lib/eiscloud/eiscloud-backup
  sudo install -m 644 deploy/*.service deploy/*.timer /etc/systemd/system/
  sudo systemctl daemon-reload
}
# systemd は、10秒に5回より多くは始めない。試験は続けて何度も始めるので、数え直させる
go() { sudo systemctl reset-failed "$@" 2>/dev/null || true; sudo systemctl start "$@"; }
told() { same "$(sudo tail -n 1 /var/lib/eiscloud-backup/sent)" "$1"; }
sent() { sudo cat /var/lib/eiscloud-backup/sent | wc -l; }
mode() { echo "$1" | sudo tee $MODE >/dev/null; }
tries() { sudo cat /run/eiscloud-after | wc -l; }
# after は、控えが終わったあとに動く
cleaned() { for _ in $(seq 50); do [ "$(tries)" -lt "$1" ] || break; sleep 0.1; done; same "$(tries)" "$1"; }
state() { sudo cat /var/lib/eiscloud-backup/state; }

# 手順の 1 から 5。はじめて置くときも、別の機械に戻すときも、同じものを通す
put_server() {
  sudo useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin eiscloud
  sudo install -d -m 755 /etc/eiscloud
  sudo install -d -m 700 -o eiscloud -g eiscloud /etc/eiscloud/key
  sudo install -d -m 755 $TO
  sudo install -m 755 "$BUILT" /usr/local/bin/eiscloud
  units
  sudo systemctl enable --now eiscloud
  answers
}
put_home() {
  # 別の機械の共有の代わり
  sudo install -d -m 700 $SHARE
  sudo chown -R eiscloud:eiscloud $SHARE
  sudo install -m 700 $HOOKS/before /etc/eiscloud/before
  sudo install -m 700 $HOOKS/after /etc/eiscloud/after
  sudo install -m 750 -g eiscloud $HOOKS/notify /etc/eiscloud/notify
}
restore() {
  no systemctl is-active eiscloud-backup
  sudo systemctl stop eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
  mode stopped
  sudo /etc/eiscloud/before
  eis backups $TO
  eis restore $TO
  sudo /etc/eiscloud/after
  sudo systemctl enable --now eiscloud eiscloud-backup.timer eiscloud-backup-watch.timer
  mode ok
  answers
}
nightly() {
  go eiscloud-backup-watch
  told 'failed eiscloud の控えが、まだ一度も取れていません'
  ran=$(tries)
  go eiscloud-backup
  same "$(state)" ok
  cleaned $((ran + 1))
  no mountpoint -q $TO
  go eiscloud-backup-watch
  told 'recovered eiscloud の控えが、また取れるようになりました'
  sudo systemctl enable --now eiscloud-backup.timer eiscloud-backup-watch.timer
  same "$(systemctl is-enabled eiscloud eiscloud-backup.timer eiscloud-backup-watch.timer | sort -u)" enabled
}

say 'サーバーを置く'
put_server

say '権限'
pid=$(systemctl show -P MainPID eiscloud)
# サーバーから見えるファイルの世界に、サーバーの利用者で入る
inside() { sudo nsenter -t "$pid" -m setpriv --reuid eiscloud --regid eiscloud --clear-groups --inh-caps=-all sh -c "$1"; }
same "$(ps -o user= -p "$pid")" eiscloud
same "$(sudo stat -c '%U %a' /var/lib/eiscloud)" 'eiscloud 700'
inside 'touch /var/lib/eiscloud/x && rm /var/lib/eiscloud/x'
for at in / /etc /usr/local/bin /var/lib /home; do no inside "touch $at/x 2>/dev/null"; done
no sudo nsenter -t "$pid" -m touch /etc/x
same "$(systemctl show -P MemoryMax eiscloud)" $((300 * 1024 * 1024))
sudo ss -ltnp | grep eiscloud | grep -F '127.0.0.9:8787'
same "$(sudo ss -ltnp | grep -c '"eiscloud"')" 1

say '強制終了しても、起動し直す'
sudo kill -9 "$pid"
answers
no test "$pid" = "$(systemctl show -P MainPID eiscloud)"
pid=$(systemctl show -P MainPID eiscloud)

say '中継から届くのは、eiscloud だけ'
python3 -m http.server 9999 --bind 127.0.0.1 >/dev/null 2>&1 &
other=$!
curl -s --retry 10 --retry-delay 1 --retry-connrefused -o /dev/null http://127.0.0.1:9999/
sudo install -D -m 644 deploy/relay.conf /etc/systemd/system/relay-try.service.d/eiscloud.conf
sudo tee /etc/systemd/system/relay-try.service >/dev/null <<'UNIT'
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'curl -s -m 5 -X POST http://127.0.0.9:8787/v1/sync | grep unauthorized'
ExecStart=/bin/sh -c '! curl -s -m 5 -o /dev/null http://127.0.0.1:9999/'
UNIT
sudo systemctl daemon-reload
denied() { systemctl show -P IPAddressDeny "$1" | tr ' ' '\n' | sort | xargs; }
same "$(denied relay-try)" '127.0.0.1/32 ::1/128'
same "$(systemctl show -P IPAddressAllow relay-try)" ''
same "$(systemctl show -P DropInPaths eiscloud)" ''
sudo systemctl start relay-try
# 付けなければ届く。上の失敗が、ほかの理由ではないこと
sudo rm -r /etc/systemd/system/relay-try.service.d
sudo systemctl daemon-reload
no sudo systemctl start relay-try
kill $other
# 間違えて eiscloud.service に付けると、動きは変わらないが、確認のコマンドで分かる
sudo install -D -m 644 deploy/relay.conf /etc/systemd/system/eiscloud.service.d/eiscloud.conf
sudo systemctl daemon-reload
sudo systemctl restart eiscloud
answers
systemctl show -P DropInPaths eiscloud | grep -F eiscloud.service.d/eiscloud.conf
sudo rm -r /etc/systemd/system/eiscloud.service.d
sudo systemctl daemon-reload
sudo systemctl restart eiscloud
answers
pid=$(systemctl show -P MainPID eiscloud)

say '家に合わせて書くもの'
HOOKS=$(mktemp -d)
cat >$HOOKS/before <<END
#!/bin/sh
case \$(cat $MODE) in
  asleep) exit 1 ;;
  nothing) exit 0 ;;
  # 機械を起こしたり、つないだりするのに、ネットワークが使えること（サーバーを止めているときは試せない）
  ok) curl -s -m 5 -X POST $URL | grep -q unauthorized || exit 1 ;;
esac
mount --bind $SHARE $TO
END
cat >$HOOKS/after <<END
#!/bin/sh
echo after >>/run/eiscloud-after
! mountpoint -q $TO || umount $TO
END
cat >$HOOKS/notify <<'END'
#!/bin/sh
# 通知のコマンドからは、データも鍵も見えない
for at in /var/lib/eiscloud /etc/eiscloud/key; do ! ls $at >/dev/null 2>&1 || exit 1; done
printf '%s %s\n' "$1" "$2" >>/var/lib/eiscloud-backup/sent
END
put_home
mode ok

say '鍵と、はじめての控え'
eis backup-key new
sudo touch /run/eiscloud-after
inside 'ls /var/lib/eiscloud' >/dev/null
no inside 'cat /etc/eiscloud/key/backup.key 2>/dev/null'
eis code "$(eis person add まえからの人 --admin)" >/dev/null
no eis backup $TO --new
same "$(ls -A $TO)" ''
sudo /etc/eiscloud/before
mountpoint $TO
eis backup $TO --new
sudo cat /etc/eiscloud/key/backup.key | eis backup-key check $TO
sudo /etc/eiscloud/after
say '毎晩の控えと通知'
nightly

say 'つながっていないとき'
for how in asleep nothing; do
  mode $how
  ran=$(tries)
  no go eiscloud-backup
  same "$(state)" not_prepared
  same "$(ls -A $TO)" ''
  cleaned $((ran + 1))
  for _ in 1 2 3; do go eiscloud-backup-watch; done
  # 同じ種類の失敗なので、通知は、2つ合わせて1回
  told 'failed eiscloud の控えを取れませんでした（not_prepared）'
  same "$(sent)" 3
done
mode ok
go eiscloud-backup eiscloud-backup-watch
told 'recovered eiscloud の控えが、また取れるようになりました'
answers

say '更新し、前のものに戻す'
# 中身は同じで、見分けがつく版
sudo install -m 755 "$BUILT" /tmp/next && echo next | sudo tee -a /tmp/next >/dev/null
place() { sudo install -m 755 "$1" /usr/local/bin/eiscloud; units; sudo systemctl restart eiscloud; }
keep
place /tmp/next
answers
# 動いたあとも、次に更新するまで、1つ前の版が残っている
cmp "$BUILT" /usr/local/bin/eiscloud.good
keep
# 動かない版を置いてしまい、やり直しても、残した版は替わらない
for _ in 1 2; do
  place /bin/false || true
  no keep
  cmp /tmp/next /usr/local/bin/eiscloud.good
done
sudo install -m 755 /usr/local/bin/eiscloud.good /usr/local/bin/eiscloud
sudo systemctl restart eiscloud
answers

say '控えから戻す'
eis person add あとからの人 >/dev/null
restore
eis person list | grep -q まえからの人
same "$(eis person list | wc -l)" 1

say '別の機械に、写した鍵で戻す'
key=$(sudo cat /etc/eiscloud/key/backup.key)
no mountpoint -q $TO
# 置いたものを全部消して、何もない機械にする。残るのは、控えと、写した鍵だけ
sudo systemctl disable --now eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
sudo rm -rf /etc/systemd/system/eiscloud* /usr/local/bin/eiscloud* /usr/local/lib/eiscloud /etc/eiscloud /var/lib/eiscloud /var/lib/eiscloud-backup $TO
sudo systemctl daemon-reload
sudo userdel eiscloud
put_server
same "$(eis person list | wc -l)" 0
put_home
sudo -u eiscloud sh -c 'umask 077; cat >/etc/eiscloud/key/backup.key' <<<"$key"
restore
eis person list | grep -q まえからの人
nightly

say '止める'
sudo systemctl disable --now eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
no systemctl is-active -q eiscloud
no systemctl is-enabled -q eiscloud
sudo test -f /var/lib/eiscloud/eiscloud.db
say '全部できた'
