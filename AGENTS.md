# このリポジトリで守ること

- 変える前に `docs/design.md` を読む。振る舞いの決まりを変えたら、同じ PR で直す
- クラウドは `data` の中身を解釈しない。サービスに固有の名前や処理を `src/` に足さない
- 「自分だけ」のデータの手がかり（中身、ID、サービス名）を、家族への返事に入れない。返事に項目を足したら `test/privacy.test.ts` と `test/simulate.ts` で見る
- 鍵のない相手への返事は、いつも同じ 401。Tailscale などの名乗りのヘッダーで人を決めない
- ログに、中身、鍵、登録番号、人の名前、ID、エラーの message を書かない
- 実名、メールアドレス、住所、LAN や Tailscale のアドレス、機器名を、コード、テスト、PR に書かない
- 待ち受けの既定は 127.0.0.1
- 依存パッケージは増やさない。要るときは PR に理由を書き、版を固定する
- `src/client/` は、http のページでも動くようにする（`crypto.randomUUID`、`navigator.locks` は使えない）
- IndexedDB のトランザクションの中で、ほかのもの（fetch など）を await しない
- 出す前に `npm run typecheck` と `npm test`。同期や共有を変えたら `npm run test:long` も回す。テストの並列は2まで
