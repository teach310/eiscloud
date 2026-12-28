# 常に動かす

Linux の機械に、systemd の常駐のサービスとして置く手順。毎晩の控えと、控えが取れていないときの通知も入る。

| ファイル | 置く場所 | 何をするか |
|---|---|---|
| `eiscloud.service` | `/etc/systemd/system/` | サーバー。常に動く |
| `eiscloud-backup.service`、`.timer` | 同じ | 毎晩 3:30 に、控えを1回取って終わる |
| `eiscloud-backup-watch.service`、`.timer` | 同じ | 毎日 9:00 に、控えが取れているかを見て終わる。取れていなければ通知する |
| `eiscloud-backup` | `/usr/local/lib/eiscloud/` | 上の2つが使うスクリプト |
| `eiscloud-backup.service.d/home.conf.example` | `/etc/systemd/system/eiscloud-backup.service.d/home.conf` | 控えの前と後に動かすコマンドを差し込む |
| `relay.conf` | `/etc/systemd/system/<Tailscale の側のユニット>.service.d/eiscloud.conf` | 中継から、ほかのサービスに届かないようにする |

家ごとに違うものは、見本に入っていない。次の3つを自分で書いて、`/etc/eiscloud/` に置く。

| ファイル | いつ動くか | 何をするか |
|---|---|---|
| `before` | 控えの前に、root で | 控えを置く機械を起こし、`/mnt/eiscloud-backup` につなぐ。つながらなければ、0 でない終了コードで終わる |
| `after` | 控えの後に、root で。`before` や控えが失敗しても動く | 外して、寝かせる |
| `notify` | 通知のとき、`eiscloud` の利用者で | 2つ目の引数の文を送る。1つ目の引数は、取れていないとき `failed`、また取れたとき `recovered`。届かなければ、0 でない終了コードで終わる |

systemd 254 以上が要る。

## どちらのユニットに、何を付けるか

Tailscale の中継は同じ機械で動き、`127.0.0.9:8787` に来る。サーバーと中継では、付けるものが逆になる。

| ユニット | 付けるもの | 理由 |
|---|---|---|
| `eiscloud.service` | `EISCLOUD_HOST=127.0.0.9`、`IPAddressAllow=localhost`（見本に入っている） | 中継が届く場所で待つ。返事を送る先は `127.0.0.1` なので、**ここで `127.0.0.1` を断つと、だれもつなげなくなる** |
| Tailscale の側のユニット | `IPAddressDeny=127.0.0.1/32 ::1/128`（`relay.conf`） | 中継が、この機械の `127.0.0.1` で待つほかのサービスにつなげないようにする |

`relay.conf` は、eiscloud の中継だけをする、別に動かす Tailscale に付ける。機械全体の Tailscale に付けると、それを使うほかのものが止まることがある。

## 置く

リポジトリのフォルダで、上から順に打つ。`eis` は、専用の利用者でコマンドを動かすための短い名前で、新しい画面を開いたら定義し直す。

```sh
eis() { sudo -u eiscloud env EISCLOUD_DB=/var/lib/eiscloud/eiscloud.db EISCLOUD_BACKUP_KEY=/etc/eiscloud/key/backup.key /usr/local/bin/eiscloud "$@"; }
```

### 1. サーバー

```sh
npm run build
sudo useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin eiscloud
sudo install -d -m 755 /etc/eiscloud
sudo install -d -m 700 -o eiscloud -g eiscloud /etc/eiscloud/key
sudo install -d -m 755 /mnt/eiscloud-backup       # 控えの置き場所をつなぐ先。root のものにしておく
sudo install -m 755 target/release/eiscloud /usr/local/bin/eiscloud
sudo install -D -m 755 deploy/eiscloud-backup /usr/local/lib/eiscloud/eiscloud-backup
sudo install -m 644 deploy/*.service deploy/*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now eiscloud
curl -s -X POST http://127.0.0.9:8787/v1/sync      # {"error":"unauthorized"} と出れば、動いている
```

最初の持ち主を作り、端末の登録番号を出す。

```sh
eis person add <名前> --admin
eis code <人のID>
```

**サーバーが動いている間は、よそから入れた `sqlite3` などのコマンドで `/var/lib/eiscloud/eiscloud.db` を開かない。** 見るだけのつもりでも、版が違うと、書き込んだものを失わせることがある。人や端末を見る、足すのは `eis` でする。どうしても開くなら、サーバーを止めてからにする。

`relay.conf` を、Tailscale の側のユニットに付ける。`127.0.0.9:8787` への中継の作り方は、ここには書いていない。

```sh
sudo install -D -m 644 deploy/relay.conf /etc/systemd/system/<Tailscale の側のユニット>.service.d/eiscloud.conf
sudo systemctl daemon-reload && sudo systemctl restart <Tailscale の側のユニット>
```

### 2. 家に合わせて書くもの

```sh
sudo install -D -m 644 deploy/eiscloud-backup.service.d/home.conf.example /etc/systemd/system/eiscloud-backup.service.d/home.conf
sudo install -m 700 <自分で書いた before> /etc/eiscloud/before
sudo install -m 700 <自分で書いた after> /etc/eiscloud/after
sudo install -m 750 -g eiscloud <自分で書いた notify> /etc/eiscloud/notify
sudo systemctl daemon-reload
```

- つないだフォルダは、`eiscloud` の利用者が書けるようにする（Windows の共有なら、つなぐときに `uid=eiscloud,gid=eiscloud`）
- `before` と `after` は root で動くので、root だけが書けるようにする。裏で動き続けるプログラムを `before` から始めても、残らない
- `notify` は、権限を絞って動く。ホームのフォルダ、データ、鍵は見えず、`sudo` も使えない。送るのに鍵が要るなら、`/etc/eiscloud/` に、`eiscloud` の利用者だけが読める形で置く
- 前と後に何もしなくてよいなら、`before`、`after`、`home.conf` は要らない

### 3. 控えの鍵

```sh
eis backup-key new         # 鍵を作る。画面には出さない
eis backup-key show        # 端末の画面に出す。パスワード管理アプリに写し、Enter で消す
```

**鍵をなくすと、控えは二度と開けない。**

### 4. はじめての控え

通知が届くことを、先に確認する。

```sh
sudo systemctl start eiscloud-backup-watch         # 「まだ一度も取れていません」と届く
```

はじめての1回だけ、手で取る。`mountpoint` が失敗したら、つながっていないので、先へ進まない。

```sh
sudo /etc/eiscloud/before
mountpoint /mnt/eiscloud-backup && eis backup /mnt/eiscloud-backup --new
eis backup-key check /mnt/eiscloud-backup          # 写した鍵を打つ（画面には出ない）。開ければ、写しは正しい
sudo /etc/eiscloud/after
```

毎晩と同じ動かし方で、もう1回取る。終わるまで待ち、だめなら失敗と出る。

```sh
sudo systemctl start eiscloud-backup
journalctl -u eiscloud-backup -n 20                # 結果の1行に "ok":true がある
sudo systemctl start eiscloud-backup-watch         # 「また取れるようになりました」と届く
sudo systemctl enable --now eiscloud-backup.timer eiscloud-backup-watch.timer
```

## 控えが取れないとき

- つながっていないときに、つなぐ先の空のフォルダへは書かない。フォルダに控えの印がなければ `not_prepared` で失敗する。つなぐ先のフォルダは root のものなので、書こうとしても書けない
- 失敗は、次の 9:00 に通知する。同じ種類の失敗では、直るまで鳴らさない。違う種類の失敗になったら、それも1回だけ通知する。また取れたら、1回だけ伝える
- 控えの timer が止まっているなどで、最後に取れてから3日を過ぎたときも、1回だけ通知する。日数は `EISCLOUD_BACKUP_LATE_DAYS`
- 通知の文に入るのは、失敗の種類（`not_prepared` など。意味は [README](../README.md) の「控えを取る、戻す」）だけ。詳しいことは `journalctl -u eiscloud-backup` で見る
- 通知のコマンドが失敗したら、次の日にまた試す。`eiscloud-backup-watch.service` も失敗になる
- 機械そのものが止まっていると、通知も出ない

時刻、日数、`EISCLOUD_BACKUP_GB` などを変えるときは、`sudo systemctl edit <ユニット>` で足す。見本のファイルを直接直すと、更新で消える。`OnCalendar=` は、空の行を先に1つ書いてから、新しい時刻を書く。

## 更新する

```sh
npm run build
sudo systemctl start eiscloud-backup               # 先に控えを取る。失敗したら、直してから進む
sudo cp -p /usr/local/bin/eiscloud /usr/local/bin/eiscloud.old
sudo install -m 755 target/release/eiscloud /usr/local/bin/eiscloud
sudo install -m 755 deploy/eiscloud-backup /usr/local/lib/eiscloud/eiscloud-backup
sudo install -m 644 deploy/*.service deploy/*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl restart eiscloud
curl -s -X POST http://127.0.0.9:8787/v1/sync      # {"error":"unauthorized"}
```

動かなければ、前のものに戻す。

```sh
sudo install -m 755 /usr/local/bin/eiscloud.old /usr/local/bin/eiscloud
sudo systemctl restart eiscloud
```

`journalctl -u eiscloud` に `unsupported_database_version` と出たら、データベースの形が違う版なので、起動しない。データは変わっていないので、前のものに戻せば動く。

## 控えから戻す

```sh
sudo systemctl stop eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
sudo /etc/eiscloud/before
eis backups /mnt/eiscloud-backup                   # 控えの一覧（時点は UTC）
eis restore /mnt/eiscloud-backup [時点]            # 時点を省くと、一番新しいもの
sudo /etc/eiscloud/after
sudo systemctl start eiscloud eiscloud-backup.timer eiscloud-backup-watch.timer
```

前のデータは消さずに、`/var/lib/eiscloud/` の中によける。戻したあとに起きることは、[README](../README.md) の「控えを取る、戻す」にある。

**別の機械に戻すとき**は、「置く」の 1 で、`person add` の手前まで進み、2 も済ませる。3 では鍵を作らず、写しておいた鍵を置く。

```sh
sudo -u eiscloud sh -c 'umask 077; stty -echo; cat >/etc/eiscloud/key/backup.key; stty echo'
```

鍵を貼り付けて Enter を押し、Ctrl-D を押す（画面には出ない）。そのあと、上の手順で戻す。

## 止める

```sh
sudo systemctl disable --now eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
```

データは `/var/lib/eiscloud/` に、鍵は `/etc/eiscloud/key/` に残る。`enable --now` でまた動く。

## 確認したことと、していないこと

GitHub の使い捨ての機械（Ubuntu）で、`test/install.sh` が、上の手順で本当に置いて動かす。確認しているのは次のこと。

- 置く、更新する、前のものに戻す、控えから戻す、止める、の手順
- サーバーが書けるのはデータのフォルダだけで、控えの鍵は見えない。強制終了しても、ひとりでに起動し直す
- `relay.conf` を付けたユニットから、`127.0.0.9:8787` には届き、`127.0.0.1` のほかのサービスには届かない
- つなぐコマンドが失敗したときと、成功と返したのにつながっていないときに、空のフォルダへ書かない。どちらでも `after` は動く

確認していないこと。

- 本物の Tailscale の中継を通した動き
- 本物の Windows の共有と、別の機械を起こす・寝かせること（代わりに、同じ機械の別のフォルダをつないだ）
- `backup-key show` の画面と、鍵を画面から打つ所（コマンドそのものは、別の試験で確認している）
- 別の機械に戻す手順のうち、画面で鍵を貼り付ける所
