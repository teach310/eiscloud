# 常に動かす

Linux の機械に、systemd の常駐のサービスとして置く手順。毎晩の控えと、控えが取れていないときの通知も入る。

| ファイル | 置く場所 | 何をするか |
|---|---|---|
| `eiscloud.service` | `/etc/systemd/system/` | サーバー。常に動く |
| `eiscloud-backup.service`、`.timer` | 同じ | 毎晩 3:30 に、控えを1回取って終わる |
| `eiscloud-backup-share.service` | 同じ | 控えの前と後に、自分で書いたコマンド（下の `before`、`after`）を動かす |
| `eiscloud-backup-watch.service`、`.timer` | 同じ | 毎日 9:00 に、控えが取れているかを見て終わる。取れていなければ通知する |
| `eiscloud-backup` | `/usr/local/lib/eiscloud/` | 控えと、取れているかを見るのに使うスクリプト |
| `relay.conf` | `/etc/systemd/system/<Tailscale の側のユニット>.service.d/eiscloud.conf` | 中継から、ほかのサービスに届かないようにする |

家ごとに違うものは、見本に入っていない。次の3つを自分で書いて、`/etc/eiscloud/` に置く。

| ファイル | いつ動くか | 何をするか |
|---|---|---|
| `before` | 控えの前に、root で | 控えを置く機械を起こし、`/mnt/eiscloud-backup` につなぐ。相手がまだ起きていないことがあるので、少し待って何度か試す。つながらなければ、0 でない終了コードで終わる |
| `after` | 控えの後に、root で。`before` や控えが失敗しても動く | 外して、寝かせる |
| `notify` | 通知のとき、`eiscloud` の利用者で | 2つ目の引数の文を送る。1つ目の引数は、取れていないとき `failed`、また取れたとき `recovered`。寝ていた機械が起きた直後にも動くので、送れなければ少し待って何度か試す。届かなければ、0 でない終了コードで終わる |

systemd 254 以上が要る。

## どちらのユニットに、何を付けるか

Tailscale の中継は同じ機械で動き、`127.0.0.9:8787` に来る。サーバーと中継では、付けるものが違う。

| ユニット | 付けるもの | 理由 |
|---|---|---|
| `eiscloud.service` | `EISCLOUD_HOST=127.0.0.9`、`IPAddressAllow=localhost`（見本に入っている。自分では何も足さない） | 中継が届く場所で待つ。返事を送る先は `127.0.0.1` なので、`127.0.0.1` を許しておく |
| Tailscale の側のユニット | `IPAddressDeny=127.0.0.1/32 ::1/128`（`relay.conf`） | 中継が、この機械の `127.0.0.1` で待つほかのサービスにつなげないようにする |

- **`relay.conf` を間違えて `eiscloud.service` に付けても、エラーにならず、何も守られない。** サーバーは今までどおり答えるので、見た目では分からない。付けたあとの確認を、必ずする
- 付けるのは、eiscloud の中継だけをする、別に動かす Tailscale。機械全体の Tailscale に付けると、それを使うほかのものが止まることがある
- 効くのは、Tailscale を `--tun=userspace-networking` で動かすときだけ。そうでないと、よその端末からの通信を、Tailscale ではなく OS が直接受けるので、ここでは断てない
- 断つのは、`127.0.0.1` と `::1` だけ。`0.0.0.0` で待つほかのサービスには、別のアドレス（`127.0.0.2` や、家の中のアドレス）を使えば届く。中継の行き先を `127.0.0.9:8787` のほかに増やさない

## 置く

**はじめて置くときも、壊れた機械の代わりに、別の機械へ控えから戻すときも、1 から 5 まで全部通す。** 違うのは、3 と 4 の中だけ。

リポジトリのフォルダで、上から順に打つ。`eis` は、専用の利用者でコマンドを動かすための短い名前で、新しい画面を開いたら定義し直す。

```sh
eis() { sudo -u eiscloud env EISCLOUD_DB=/var/lib/eiscloud/eiscloud.db EISCLOUD_BACKUP_KEY=/etc/eiscloud/key/backup.key /usr/local/bin/eiscloud "$@"; }
```

### 1. サーバーと中継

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

**サーバーが動いている間は、よそから入れた `sqlite3` などのコマンドで `/var/lib/eiscloud/eiscloud.db` を開かない。** 見るだけのつもりでも、版が違うと、書き込んだものを失わせることがある。人や端末を見る、足すのは `eis` でする。どうしても開くなら、サーバーを止めてからにする。

`relay.conf` を、Tailscale の側のユニットに付ける。`relay` には、そのユニットの名前を入れる。`127.0.0.9:8787` への中継の作り方は、ここには書いていない。

```sh
relay=<Tailscale の側のユニット>.service
sudo install -D -m 644 deploy/relay.conf /etc/systemd/system/$relay.d/eiscloud.conf
sudo systemctl daemon-reload && sudo systemctl restart $relay
```

付いたかを確認する。

```sh
systemctl show -P IPAddressDeny $relay            # 127.0.0.1/32 と ::1/128 の2つが出る。何も出なければ、付いていない
systemctl show -P IPAddressAllow $relay           # 何も出ない（出たら、そちらが勝ち、断てない）
systemctl show -P DropInPaths eiscloud            # eiscloud.service.d/eiscloud.conf が出たら、付ける先を間違えている。消す
```

そのあと、別の端末から、中継の名前で eiscloud が開けることと、この機械のほかのサービスのポートにはつながらないことを見る。

### 2. 家に合わせて書くもの

```sh
sudo install -m 700 <自分で書いた before> /etc/eiscloud/before
sudo install -m 700 <自分で書いた after> /etc/eiscloud/after
sudo install -m 750 -g eiscloud <自分で書いた notify> /etc/eiscloud/notify
```

- つないだフォルダは、`eiscloud` の利用者が書けるようにする（Windows の共有なら、つなぐときに `uid=eiscloud,gid=eiscloud`）
- `before` と `after` は root で動くので、root だけが書けるようにする
- `notify` は、権限を絞って動く。ホームのフォルダ、データ、鍵は見えず、`sudo` も使えない。送るのに鍵が要るなら、`/etc/eiscloud/` に、`eiscloud` の利用者だけが読める形で置く
- 置き場所をつなぎっぱなしにするなら、`before` と `after` は置かず、このあとの `sudo /etc/eiscloud/before` と `after` の行も飛ばす

### 3. 控えの鍵

**はじめて置くとき**は、作って写す。**鍵をなくすと、控えは二度と開けない。**

```sh
eis backup-key new         # 鍵を作る。画面には出さない
eis backup-key show        # 端末の画面に出す。パスワード管理アプリに写し、Enter で消す
```

**控えから戻すとき**は、作らずに、写しておいた鍵を置く。打ったら、鍵を貼り付けて Enter を押し、Ctrl-D を押す（画面には出ない）。

```sh
sudo -u eiscloud sh -c 'umask 077; stty -echo; cat >/etc/eiscloud/key/backup.key; stty echo'
```

### 4. 中身

**はじめて置くとき**は、最初の持ち主を作り、端末の登録番号を出す。

```sh
eis person add <名前> --admin
eis code <人のID>
```

続けて、はじめての1回だけ、控えを手で取る。`mountpoint` が失敗したら、つながっていないので、先へ進まない（置き場所が、つないだものではなく、この機械のフォルダなら、`mountpoint` は要らない）。

```sh
sudo /etc/eiscloud/before
mountpoint /mnt/eiscloud-backup && eis backup /mnt/eiscloud-backup --new
eis backup-key check /mnt/eiscloud-backup          # 写した鍵を打つ（画面には出ない）。開ければ、写しは正しい
sudo /etc/eiscloud/after
```

**控えから戻すとき**は、下の「控えから戻す」をする。人も端末も、控えから戻る。

### 5. 毎晩の控えと通知

```sh
sudo systemctl start eiscloud-backup-watch         # 「まだ一度も取れていません」と届く
sudo systemctl start eiscloud-backup               # 毎晩と同じ動かし方で取る。だめなら、失敗と出る
journalctl -u eiscloud-backup -n 20                # 結果の1行に "ok":true がある
sudo systemctl start eiscloud-backup-watch         # 「また取れるようになりました」と届く
sudo systemctl enable --now eiscloud-backup.timer eiscloud-backup-watch.timer
systemctl is-enabled eiscloud eiscloud-backup.timer eiscloud-backup-watch.timer    # 3つとも enabled。違えば、再起動のあとに動かない
```

## 控えが取れないとき

- つながっていないときに、つなぐ先の空のフォルダへは書かない。フォルダに控えの印がなければ `not_prepared` で失敗する。`before` が失敗したときも同じ。つなぐ先のフォルダは root のものなので、書こうとしても書けない
- 失敗は、次の 9:00 に通知する。同じ種類の失敗は、毎日は鳴らさず、直らなければ7日ごとにもう一度通知する（日数は `EISCLOUD_BACKUP_REMIND_DAYS`）。違う種類の失敗になったら、それも通知する。また取れたら、1回だけ伝える
- 控えの timer が止まっているなどで、最後に取れてから3日を過ぎたときも通知する。失敗を伝えたあとで、控えが3日より長く動いていないときも同じ。日数は `EISCLOUD_BACKUP_LATE_DAYS`。どちらの日数も、読めない書き方なら、7日と3日を使う
- 通知の文に入るのは、失敗の種類（`not_prepared` など。意味は [README](../README.md) の「控えを取る、戻す」）だけ。詳しいことは `journalctl -u eiscloud-backup -u eiscloud-backup-share` で見る
- 通知のコマンドが失敗したら、次の日にまた試す。`eiscloud-backup-watch.service` も失敗になる
- 手で動かしている控えと 3:30 が重なると、あとから始まったほうが `running` で失敗し、通知される。手で動かしたほうが取れていれば、心配は要らない
- 機械そのものか、見る側の `eiscloud-backup-watch.timer` が止まっていると、通知も出ない
- `after` が失敗しても、通知は出ない。`systemctl status eiscloud-backup-share` に失敗と出る

時刻、日数、`EISCLOUD_BACKUP_GB` などを変えるときは、`sudo systemctl edit <ユニット>` で足す。見本のファイルを直接直すと、更新で消える。`OnCalendar=` は、空の行を先に1つ書いてから、新しい時刻を書く。

## 更新する

はじめに、いま動いている版を残す。動いていなければ、何も写さない。だから、動かない版を置いてしまってやり直すときも、上からそのまま打ってよい。

```sh
curl -s -X POST http://127.0.0.9:8787/v1/sync | grep -q unauthorized && sudo install -m 755 /proc/$(systemctl show -P MainPID eiscloud)/exe /usr/local/bin/eiscloud.good
```

起動はするが不具合のある版から、直した版へ進むときは、これを打たない。打つと、残してある前の版が、不具合のある版に替わる。

```sh
npm run build
sudo systemctl start eiscloud-backup               # 先に控えを取る。失敗しても、結果の1行に "saved":true があれば、控えはできている。なければ、直してから進む
sudo install -m 755 target/release/eiscloud /usr/local/bin/eiscloud
sudo install -m 755 deploy/eiscloud-backup /usr/local/lib/eiscloud/eiscloud-backup
sudo install -m 644 deploy/*.service deploy/*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl restart eiscloud
curl -s -X POST http://127.0.0.9:8787/v1/sync      # {"error":"unauthorized"} と出れば、動いている
```

動かないか、あとから不具合に気づいたら、残した版に戻す。次に更新するまでは、いつでも戻せる。

```sh
sudo install -m 755 /usr/local/bin/eiscloud.good /usr/local/bin/eiscloud
sudo systemctl restart eiscloud
```

- これで戻るのは実行ファイルだけ。ユニットやスクリプトも戻すなら、リポジトリを前の版にしてから、`eiscloud-backup` とユニットを置く行と、`daemon-reload` を打つ
- 更新したあと、`journalctl -u eiscloud` に `unsupported_database_version` と出たら、データベースの形が違う版なので、起動していない。データは変わっていないので、残した版に戻せば動く

## 控えから戻す

別の機械に戻すときは、先に「置く」の 1 から 3 までを済ませ、終わったら 5 へ進む。

戻せるのは、データベースの形が、控えを取ったときと同じ版だけ。違えば `unsupported_database_version` と出て、何も変えずに終わる。そのときは、控えを取ったころの版をリポジトリから作って置き、戻してから更新する。

控えを取っている途中でないことを見る。`activating` と出たら、終わるのを待つ。

```sh
systemctl is-active eiscloud-backup
```

```sh
sudo systemctl stop eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
sudo /etc/eiscloud/before
eis backups /mnt/eiscloud-backup                   # 控えの一覧（時点は UTC）
eis restore /mnt/eiscloud-backup [時点]            # 時点を省くと、一番新しいもの
sudo /etc/eiscloud/after
sudo systemctl enable --now eiscloud eiscloud-backup.timer eiscloud-backup-watch.timer
```

前のデータは消さずに、`/var/lib/eiscloud/` の中によける。戻したあとに起きることは、[README](../README.md) の「控えを取る、戻す」にある。

## 止める

```sh
sudo systemctl disable --now eiscloud-backup.timer eiscloud-backup-watch.timer eiscloud
```

控えを取っている途中なら、それは終わるまで続く。データは `/var/lib/eiscloud/` に、鍵は `/etc/eiscloud/key/` に残る。`enable --now` でまた動く。

## 確認したことと、していないこと

GitHub の使い捨ての機械（Ubuntu）で、`test/install.sh` が、上の手順で本当に置いて動かす。確認しているのは次のこと。

- 置く、更新する、残した版に戻す、控えから戻す、別の機械に戻す（全部消して、はじめから置き直す）、止める、の手順。どちらの置き方でも、サーバーと2つの timer が、再起動のあとも始まる設定になっている
- サーバーが書けるのはデータのフォルダだけで、控えの鍵は見えない。強制終了しても、ひとりでに起動し直す
- `relay.conf` を付けたユニットから、`127.0.0.9:8787` には届き、`127.0.0.1` のほかのサービスには届かない。間違えて `eiscloud.service` に付けると、手順の確認のコマンドで分かる
- つなぐコマンドが失敗したときと、成功と返したのにつながっていないときに、空のフォルダへ書かない。どちらでも `after` は動く

確認していないこと。

- 本物の Tailscale の中継を通した動き
- 本物の Windows の共有と、別の機械を起こす・寝かせること（代わりに、同じ機械の別のフォルダをつないだ）
- `backup-key show` の画面と、鍵を画面から打つ所（コマンドそのものは、別の試験で確認している）
- 画面で鍵を貼り付ける所
- 本当の再起動と、寝て起きた直後の動き
