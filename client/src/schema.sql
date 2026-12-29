-- 端末の手元の記録。中身は src/client/store.ts の表と同じで、一覧で持っていたものを別の表に分けてある。
-- 形を変えたら、store.rs の VERSION を上げ、前の形から移す

-- me（登録）、token、seen（画面がどこまで届いているか）、n（送信待ちの番号）、mark、sweep、
-- sending（ファイルを送っているものと、その期限）、erasing（store.rs の ERASING）。値は JSON
CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT NOT NULL) STRICT;

CREATE TABLE groups (
  k TEXT PRIMARY KEY,
  service TEXT NOT NULL,
  owner TEXT NOT NULL,
  scope TEXT NOT NULL,
  stamp INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  rev INTEGER NOT NULL,   -- サーバーが付けた番号のまま。受け取り直しで seq を 0 に戻しても変えない
  ready INTEGER NOT NULL, -- 中身が全部届いたか。届き切るまでは画面に出さない
  mark INTEGER NOT NULL
) STRICT;

CREATE TABLE items (
  n INTEGER PRIMARY KEY,
  group_id TEXT NOT NULL,
  id TEXT NOT NULL,
  deleted INTEGER NOT NULL,
  ver TEXT NOT NULL,
  stamp INTEGER NOT NULL,
  rev INTEGER NOT NULL,
  born INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  was TEXT,
  known TEXT,
  mark INTEGER NOT NULL,
  other INTEGER NOT NULL,    -- 前に登録していた、別のサーバーから受け取った。番号は比べられない
  UNIQUE (group_id, id)
) STRICT;
-- 件の中身。印だけを変えるとき（受け取り直しなど）に、中身まで書き直さないように分けてある
CREATE TABLE contents (
  n INTEGER PRIMARY KEY REFERENCES items ON DELETE CASCADE,
  data TEXT NOT NULL         -- JSON
) STRICT;
-- いまの版が使うファイル
CREATE TABLE refs (
  group_id TEXT NOT NULL,
  item TEXT NOT NULL,
  pos INTEGER NOT NULL,
  id TEXT NOT NULL,
  size INTEGER NOT NULL,
  hash TEXT NOT NULL,
  missing INTEGER NOT NULL,
  PRIMARY KEY (group_id, item, pos),
  FOREIGN KEY (group_id, item) REFERENCES items (group_id, id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX refs_file ON refs (group_id, id);

-- まだ送れたと確認できていない変更。k の順に送る
CREATE TABLE outbox (
  k INTEGER PRIMARY KEY,
  uid TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL,        -- group、put、delete、share
  service TEXT NOT NULL,
  group_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  id TEXT,
  data TEXT,                 -- JSON
  scope TEXT,
  base INTEGER,
  base_ver TEXT,
  seen TEXT,
  cancels TEXT,              -- JSON の配列
  tried INTEGER NOT NULL,    -- 一度でも送ろうとしたか
  since INTEGER NOT NULL,    -- 続けて書いた分をまとめたときの、最初に書いた時刻
  misses INTEGER NOT NULL    -- ファイルがサーバーにないと断られ、送り直した回数
) STRICT;
CREATE INDEX outbox_item ON outbox (group_id, id, k);
CREATE TABLE outbox_files (
  k INTEGER NOT NULL REFERENCES outbox ON DELETE CASCADE ON UPDATE CASCADE,
  pos INTEGER NOT NULL,
  id TEXT NOT NULL,
  PRIMARY KEY (k, pos)
) STRICT, WITHOUT ROWID;
CREATE INDEX outbox_files_id ON outbox_files (id);
-- 「家族にする」を押した画面にあった件と版
CREATE TABLE outbox_shown (
  k INTEGER NOT NULL REFERENCES outbox ON DELETE CASCADE ON UPDATE CASCADE,
  id TEXT NOT NULL,
  ver TEXT NOT NULL,
  pos INTEGER NOT NULL,
  PRIMARY KEY (k, id)
) STRICT, WITHOUT ROWID;
CREATE INDEX outbox_shown_pos ON outbox_shown (k, pos);

-- クラウドに入れられず、この端末だけに残っているもの
CREATE TABLE held (
  k TEXT PRIMARY KEY,
  kind TEXT NOT NULL,        -- put、share
  service TEXT NOT NULL,
  group_id TEXT NOT NULL,
  id TEXT NOT NULL,
  data TEXT NOT NULL,        -- JSON
  scope TEXT NOT NULL,
  reason TEXT NOT NULL,
  wrote_at INTEGER NOT NULL
) STRICT;
CREATE TABLE held_files (
  k TEXT NOT NULL REFERENCES held ON DELETE CASCADE,
  pos INTEGER NOT NULL,
  id TEXT NOT NULL,
  PRIMARY KEY (k, pos)
) STRICT, WITHOUT ROWID;
CREATE INDEX held_files_id ON held_files (id);

-- この端末にあるファイル。中身は bodies フォルダに置く
CREATE TABLE files (
  group_id TEXT NOT NULL,
  id TEXT NOT NULL,
  size INTEGER NOT NULL,
  hash TEXT,                 -- 全部を読み終えるまでは空
  -- adding : 足している途中
  -- unsent : 中身は端末にあり、まだサーバーが預かったと言っていない
  -- getting: 受け取っている途中
  -- here   : 端末にもサーバーにもある。置き場が足りなければ捨ててよい（送信待ちの変更が使っていなければ）
  state TEXT NOT NULL,
  body TEXT NOT NULL,        -- 中身の名前。別のまとまりに入れ直したときは、2つの行が同じ中身を指す
  added INTEGER NOT NULL,    -- この端末で足した
  at INTEGER NOT NULL,       -- 最後に開いた時
  sent INTEGER NOT NULL,     -- サーバーに届いた量
  resend INTEGER NOT NULL,   -- サーバーにないと分かったので、使う変更がなくても送る
  ask INTEGER NOT NULL,      -- 控えから戻したあと、サーバーに残っているかを尋ねる。なくても、使う版がなければ送らない
  denied INTEGER NOT NULL,   -- まとまりが見えないと断られたので、送るのをやめている。中身は端末にしかない
  lost TEXT,                 -- 控えから戻して失われた時点の印。まとまりが見えなくなっていても、中身だけは送り直す
  gone INTEGER NOT NULL,     -- まとまりは見えなくなった。送り終えたら消す。それまでも、画面には出さない
  checking INTEGER NOT NULL, -- まとまりを受け取り直している。終わったときに、まだ使われているかを見る
  error TEXT,
  PRIMARY KEY (group_id, id)
) STRICT;
CREATE INDEX files_body ON files (body);
-- 部分ごとのハッシュ。受け取っているときは、ここにある分だけが、ディスクに書き切ってある
CREATE TABLE hashes (
  body TEXT NOT NULL,
  n INTEGER NOT NULL,
  hash TEXT NOT NULL,
  PRIMARY KEY (body, n)
) STRICT, WITHOUT ROWID;
