# eiscloud

iCloud のように使える、自宅サーバー。どのサービス（ファイル置き場、メモなど）のデータも預かり、自分の端末どうしと家族の間でそろえる。

このリポジトリにあるのは、その中心の「データの部屋」と「ファイルの部屋」。画面はない。

- **サーバー**（`server/`、Rust）：人と端末の登録、データの保存、同期、共有、履歴とゴミ箱、ファイルの保管
- **端末側のライブラリ**（`src/client/`、TypeScript）：ブラウザで動く。オフラインで書いた分をためて、つながったら送る
- **やりとりの型と上限**（`src/shared/`）：端末側が使う。サーバーの `server/src/protocol.rs` は、これと同じにする

## しくみ

- 預かる単位は**1件**。中身はサービスが決める JSON で、クラウドは意味を知らない。新しいサービスを足しても、クラウドは直さなくてよい
- 件は必ず1つの**まとまり**に入る。まとまりが、サービス名、持ち主、「自分だけ（`private`）」か「家族（`family`）」かを持つ。メモなら、メモ1つがまとまり、メモの本文と各行がその中の件になる
- 写真や書類の中身は、**ファイル**として別に預かる。件の `data` には名前や種類だけを入れ、どのファイルを使うかを付けて書く。小さく分けて送るので、切れても続きから送れる。見える人は、使っている件と同じ
- 同じ件を2台で直したら、あとから書いた方を表示し、負けた方は履歴に残す。片方が消し、片方が直したら、残す
- 前の版と消したものは30日間残り、戻せる。どこからも使われなくなったファイルは、そのあとさらに30日残してから消す
- サーバーを控えの古い時点に戻しても、端末がつなぐと、足りない分が端末からサーバーに戻る。控えのあとの共有は「自分だけ」で戻るので、もう一度押す。控えのあとに消したものは、戻ることがある

設計の決まりは [docs/design.md](docs/design.md) にある。

## サーバーを動かす

Linux で動く。ビルドには Rust 1.101 と C のコンパイラーが要る。できるのは `target/release/eiscloud` の1つだけで、動かすのにほかのものは要らない。

```sh
npm run build                          # 中身は cargo build --release
PATH="$PWD/target/release:$PATH"
eiscloud person add <名前> --admin     # 最初の持ち主を作る。ID が出る
eiscloud code <人のID>                 # 端末の登録番号を出す（10分間、1回だけ使える）
eiscloud serve                         # http://127.0.0.1:8787 で待つ
```

| 環境変数 | 意味 | 既定 |
|---|---|---|
| `EISCLOUD_DB` | データベースの場所 | `./data/eiscloud.db` |
| `EISCLOUD_HOST` | 待ち受ける場所 | `127.0.0.1` |
| `EISCLOUD_PORT` | ポート | `8787` |
| `EISCLOUD_FILES` | 預かったファイルを置くフォルダ | データベースと同じ場所の `eiscloud.files` |
| `EISCLOUD_FILES_GB` | ファイルを全部で何 GB まで預かるか。前の版、ゴミ箱、送りかけも数える | `30` |
| `EISCLOUD_FREE_GB` | ディスクの空きが、これより少なくなるなら預からない | `5` |

ほかのコマンド（端末の一覧、外す、など）は `eiscloud` だけで打つと出る。サーバーを動かしたまま使える。

データベースを写すときは、ファイルをそのままコピーせず、SQLite の `VACUUM INTO` か backup の機能を使う。戻すときはサーバーを止め、ファイルを置き換え（`-wal` と `-shm` は消す）、起動する。特別な操作は要らない。ファイルのフォルダは、データベースを戻すときも、そのまま残す。控えのあとに届いたファイルも、端末が件を送り直せば、また使える。控えのあとに外した端末は登録が復活するので、もう一度外す。

ファイルのフォルダも写すときは、データベースを先に写す。`whole` の中は書き換わらないので、動かしたままコピーしてよい。戻したあとに中身が足りないファイルは、持っている端末がつなぐと送り直される。だれも持っていなければ、件は残り、「中身がない」と出る。

## サービスから使う

ページは、クラウドと同じ場所（同じホストとポート）から出す。

```ts
import { Cloud } from 'eiscloud/client';

const cloud = await Cloud.open();
if (!cloud.person) await cloud.register(code, 'わたしの端末'); // 端末ごとに1回だけ
cloud.onChange(draw);
cloud.start(); // 開いている間、定期的に同期する

const memo = await cloud.write((w) => {
  const g = w.createGroup('notes', 'private');
  w.put(g, 'memo', { title: '買うもの' });
  w.put(g, 'line1', { parent: 'memo', order: 'a', text: '牛乳' });
  return g;
});
await cloud.write((w) => w.share(memo, 'family'));
const lines = await cloud.items('notes', memo);
```

ファイルは、足してから、件と一緒に書く。

```ts
const id = await cloud.addFile(memo, blob); // 端末に残る。オフラインでもよい
await cloud.write((w) => w.put(memo, 'photo', { name: '写真.jpg', type: 'image/jpeg', file: id }, [id]));
const same = await cloud.openFile(memo, id); // 一度開くと、オフラインでも開ける
```

- `write` は、つながっていなくても成功する。送れていない変更の数は `pendingCount()`
- **送れなかった分**：オフラインで書いている間に、ほかの端末で共有が切り替わることがある。そのとき、書いた分はクラウドに入れず、端末に残す。`held()` で件数と中身を取り、本人に選んでもらう
  - `scope_changed`（「自分だけ」のつもりで書いたが、いまは「家族」）：`resendHeld(key, 'family')` か `discardHeld(key)`
  - `not_found`（まとまりが見えなくなった）：`saveHeldAsNew(key)` か `discardHeld(key)`
  - `no_file`（使うファイルが、サーバーにも端末にもない）：`resendHeld(key, scope)` か `discardHeld(key)`
- **取りやめた共有**：「家族にする」を押したとき、別の端末で書いた分がまだ画面に出ていなかったら、「自分だけ」のままにする。サーバーを控えから戻したときも、控えのあとの共有は「自分だけ」に戻る。`blockedShares()` にそのまとまりの ID が入る。本人に中身を見せ、もう一度 `share` してもらう。オンラインだけの動きでは、`write` が `unseen` で失敗する。生きている件が 20,000 件を超えるまとまりは共有できず、`share` が `too_large` で失敗する
- **ファイル**：`files()` で、送る・受け取る量の進み具合を見る。`stopFile()` で送るのをやめる（使っている、まだ送っていない書き込みも取り消す）。控えから戻したサーバーに送り直している間は、最後の1つかもしれないので、書き込みだけを取り消して中身は残す。取りやめるものがなければ `false` を返す。サーバーの置き場がいっぱいなら `error` が `full` になり、空けば送る。使っている量は `fileUsage()`。件の `files` で `missing` が `true` なら、中身がどこにも残っていない
- まだ送っていないファイルは、送り終わるまで端末に残る。まとまりが見えなくなっても `openFile` で開けるので、別のまとまりに足し直せる。どの件にも使わないまま7日たつと消える
- ファイルを使っている件を書き直すときは、毎回 `files` を渡す。渡さなければ、使わなくなったとみなす
- `openFile` が返す中身は、家族が入れたものかもしれない。画像として出すのはよいが、ページやスクリプトとして開かない
- ファイルの付いた「送れなかった分」を `saveHeldAsNew` で残すと、ファイルの ID が変わる。`data` を新しい ID に直す関数を、2つ目の引数に渡す
- `forget()`：この端末に残っているものを全部消す。人が替わるときに使う
- `history` / `trash` / `restore`：前の版と、消したもの。つながっているときだけ見られる。`ownerOnly` が付いた版は、家族には見えていない。家族のまとまりに戻すと見えるようになるので、戻す前に本人に伝える
- 親を消した件の子が、別の端末の直しで残ることがある。親のない件を見つけたときの見せ方は、サービスが決める

**オンラインだけの動き**（`Cloud.open({ mode: 'online' })`）：Tailscale のない端末が、家の中の http のページから使うときのもの。端末には鍵だけを残す。`write` は、サーバーが受け取るまで待つ。だめなら `NotSavedError` を投げる。`maybeSaved` が `true` なら、届いたかどうか分からない。`retry()` で送り直せば、二重にならない。

## 開発

```sh
npm ci
npx playwright-core install chromium   # ブラウザのテストに使う
npm run typecheck                      # TypeScript の型
npm run check                          # Rust の書き方（cargo fmt、clippy）
npm test                               # テスト用のビルドと、全部のテスト
npm run test:long -- --minutes 30      # 長いランダム試験（--rewind で、控えから戻す場合だけ）
npm run test:long -- --seed 123        # 同じ種なら、必ず同じ結果になる
npm run test:long -- --small 4         # 小さな場面を、4手までの全部の手順で調べる（数時間）
npm run test:big                       # 2GB のファイルを送って受け取り、速さとメモリを測る（空きが 6GB ほど要る）
```

開発には Node 24 も要る。テストは TypeScript で書き、本物のサーバーを動かすものと、試験用の実行ファイル（`testkit/`）でサーバーの中を直接呼ぶものがある。`testkit/` は、時刻と乱数を決めたり、控えから戻したりするためのもので、`eiscloud` には入らない。
