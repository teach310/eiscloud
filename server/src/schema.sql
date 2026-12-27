CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
INSERT INTO meta VALUES ('seq', 0);

-- 印の署名に使う。控えにも入るので、戻したあとも前の印を確かめられる
CREATE TABLE secret (value TEXT NOT NULL);

-- 世代。サーバーが起動するたびに1行増える。to_seq は、その世代で配った最後の番号
CREATE TABLE boots (id TEXT PRIMARY KEY, from_seq INTEGER NOT NULL, to_seq INTEGER) WITHOUT ROWID;

CREATE TABLE people (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, admin INTEGER NOT NULL, created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE devices (
  id TEXT PRIMARY KEY, person TEXT NOT NULL REFERENCES people(id), name TEXT NOT NULL,
  key_hash TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, batch INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE codes (
  hash TEXT PRIMARY KEY, person TEXT NOT NULL REFERENCES people(id), expires_at INTEGER NOT NULL
) WITHOUT ROWID;

-- まとまり。共有の状態はここだけにあり、中の件は持たない（切り替えが1行の更新で済む）
CREATE TABLE groups (
  id TEXT PRIMARY KEY, service TEXT NOT NULL, owner TEXT NOT NULL REFERENCES people(id),
  scope TEXT NOT NULL CHECK (scope IN ('private', 'family')),
  stamp INTEGER NOT NULL, seq INTEGER NOT NULL, device TEXT NOT NULL
);
CREATE INDEX groups_seq ON groups(seq);

-- 1件の、いまの版。消したものは data を NULL にした行だけを残し続ける（古い端末が生き返らせないため）
CREATE TABLE items (
  group_id TEXT NOT NULL REFERENCES groups(id), id TEXT NOT NULL,
  data TEXT, deleted INTEGER NOT NULL,
  ver TEXT NOT NULL, stamp INTEGER NOT NULL, rev INTEGER NOT NULL, seq INTEGER NOT NULL,
  device TEXT,                -- 書いた画面。どの画面にも出ていないはずの版（負けたあと生き返った）なら NULL。比べるときは IS を使う
  person TEXT NOT NULL,
  fam INTEGER NOT NULL,       -- この版が「家族」だった間に見えていたか
  recovered INTEGER NOT NULL, -- 控えから戻したあと、端末から送り直された版か
  born INTEGER NOT NULL,      -- いまの中身になったときの rev。送り直された版では、失われる前の番号
  was TEXT,                   -- 消した件なら、消した版の ver
  UNIQUE (group_id, id)
);
CREATE INDEX items_seq ON items(seq);

-- 前の版、消す直前の版（trash）、同時に直して負けた版（lost）
CREATE TABLE versions (
  n INTEGER PRIMARY KEY,
  group_id TEXT NOT NULL, id TEXT NOT NULL,
  data TEXT NOT NULL, ver TEXT NOT NULL, stamp INTEGER NOT NULL, rev INTEGER NOT NULL,
  device TEXT, person TEXT NOT NULL,
  fam INTEGER NOT NULL, lost INTEGER NOT NULL, trash INTEGER NOT NULL,
  kept_at INTEGER NOT NULL
);
CREATE INDEX versions_item ON versions(group_id, id);
CREATE INDEX versions_kept ON versions(kept_at);

-- 受け取り済みの変更。同じ変更が2回届いても1回分にする
CREATE TABLE ops (
  device TEXT NOT NULL, uid TEXT NOT NULL, batch INTEGER NOT NULL, at INTEGER NOT NULL, status TEXT NOT NULL,
  PRIMARY KEY (device, uid)
) WITHOUT ROWID;

-- どの端末にどのまとまりを渡したか。渡していない端末には「見えなくなった」とも言わない
CREATE TABLE seen (device TEXT NOT NULL, group_id TEXT NOT NULL, PRIMARY KEY (device, group_id)) WITHOUT ROWID;
