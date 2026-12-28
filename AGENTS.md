# このリポジトリで守ること

- 変える前に `docs/design.md` を読む。振る舞いの決まりを変えたら、同じ PR で直す
- クラウドは `data` の中身を解釈しない。サービスに固有の名前や処理を `src/` と `server/` に足さない
- 「自分だけ」のデータの手がかり（中身、ID、サービス名）を、家族への返事に入れない。返事に項目を足したら `test/privacy.test.ts` と `test/simulate.ts` で見る
- 鍵のない相手への返事は、いつも同じ 401。Tailscale などの名乗りのヘッダーで人を決めない
- ログに、中身、鍵、登録番号、人の名前、ID、エラーの message を書かない
- 実名、メールアドレス、住所、LAN や Tailscale のアドレス、機器名を、コード、テスト、PR に書かない
- 待ち受けの既定は 127.0.0.1
- 依存パッケージ（npm もクレートも）は増やさない。要るときは PR に理由を書き、版を `=` で固定する
- サーバーの JSON の読み書きは JavaScript と同じにする（`server/src/json.rs`、`test/json.test.ts`）。上限や ID の形を変えたら、`src/shared/protocol.ts` と `server/src/protocol.rs` の両方を直す
- ファイルは、ディスクへ書き切ってから「預かった」と記録する。本文をメモリに丸ごと載せない。ディスクの読み書きを、データベースと HTTP のスレッドでしない
- できている控えには、上書きしない。`server/src/backup.rs` を変えたら、`npm run test:long -- --backup` も回す
- 控えの置き場所の読み書きは、`server/src/shelf.rs` の `Guarded` だけでする。道の文字で開くのは、コマンドのはじめの1回だけ（`backup::open`）。開き直したり、道の文字を使う関数（`std::fs` など）で触ったりすると、途中でリンクに替えられたときに、サーバーの原本を消す
- 控えの鍵は `backup-key show` のほかに出さない。暗号にせずに控えを書く道を作らない。控えの形（`server/src/seal.rs`、`docs/design.md` の「控えの暗号」）を変えると、前の控えが開けなくなる。`test/backup-v1/` は作り直さない
- リクエストの処理で panic しない。`unsafe` は使わない
- 試験のための入口は `testkit/` にだけ足す。`server/` に、試験のときだけ動く道を作らない
- `src/client/` は、http のページでも動くようにする（`crypto.randomUUID`、`navigator.locks` は使えない）
- IndexedDB のトランザクションの中で、ほかのもの（fetch など）を await しない
- 出す前に `npm run typecheck`、`npm run check`、`npm test`。同期や共有を変えたら `npm run test:long` も回す。控えから戻したあとの決まり（`docs/design.md` の表）を変えたら、`npm run test:long -- --small 4` と `--small 3 --rebuild` も回す。ビルドとテストの並列は2まで
