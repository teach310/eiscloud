# 長い試験

マージする版で1回、変えた所の分だけ回す。

- 当たる行が複数あれば全部回す。なければ回さない
- 回したあとに、直しや main の取り込みで表の所が変わったら、その行だけ回し直す。文書だけの変更なら要らない
- main へ直接 push すると、CI の `npm test` は走らない。そのときは手元で回す

| 変えた所 | 回すもの |
|---|---|
| 同期、共有 | `npm run test:long` |
| 控えから戻したあとの決まり（`docs/design.md` の表） | `npm run test:long -- --small 4` と `--small 3 --rebuild` |
| `server/src/backup.rs` | `npm run test:long -- --backup` |
| `drive/` の決め方 | `DRIVE_SEEDS=20000 cargo test -p eisdrive --test random` |
| `drive-sync/` | `SYNC_SEEDS=2000 cargo test -p eisdrive-sync --test random` |
| `drive-link/` | `LINK_SEEDS=150 cargo test -p eisdrive-link --test random` |
