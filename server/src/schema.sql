CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
INSERT INTO meta VALUES ('seq', 0);
-- 'moved' があれば、作り直したか、控えから戻したサーバー
-- 'uncounted' があれば、控えから戻したあと、まだ起動していない

-- 印の署名に使う。控えにも入るので、戻したあとも前の印を確かめられる
CREATE TABLE secret (value TEXT NOT NULL);

-- 世代。サーバーが起動するたびに1行増える。to_seq は、その世代で配った最後の番号
CREATE TABLE boots (id TEXT PRIMARY KEY, from_seq INTEGER NOT NULL, to_seq INTEGER) WITHOUT ROWID;

CREATE TABLE people (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, admin INTEGER NOT NULL, created_at INTEGER NOT NULL,
  waiting INTEGER NOT NULL,   -- 作り直したサーバーで、家族の端末が持ち主として知っていただけの、まだつないでいない人
  -- 本人の端末だけに渡す。id は、これのハッシュ。--id で足した人は、はじめの端末がつなぐまで NULL で、id のハッシュとも合わない
  secret TEXT
) WITHOUT ROWID;
CREATE TABLE devices (
  id TEXT PRIMARY KEY, person TEXT NOT NULL REFERENCES people(id), name TEXT NOT NULL,
  key_hash TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, batch INTEGER NOT NULL DEFAULT 0,
  -- 別のサーバーのデータを持って登録した端末。そのサーバーの印を、失われた時点の印として受け付ける
  moved INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE codes (
  hash TEXT PRIMARY KEY, person TEXT REFERENCES people(id), expires_at INTEGER NOT NULL,
  -- person が NULL なら、作り直し用。この名前の人を、端末が覚えている ID で作る
  name TEXT, admin INTEGER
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
  born INTEGER NOT NULL,      -- いまの版になったときの番号。送り直されても変えない
  was TEXT,                   -- 消した件なら、消した版の ver
  files INTEGER NOT NULL,     -- この版が使うファイルの数。中身は uses にある
  known TEXT,                 -- いまの版より前で、家族に最後に見えていた版の ver
  UNIQUE (group_id, id)
);
CREATE INDEX items_seq ON items(seq);

-- 前の版、消す直前の版（trash。1 は「家族」、2 は「自分だけ」の間に消した）、同時に直して負けた版（lost）
CREATE TABLE versions (
  n INTEGER PRIMARY KEY,
  group_id TEXT NOT NULL, id TEXT NOT NULL,
  data TEXT NOT NULL, ver TEXT NOT NULL, stamp INTEGER NOT NULL, rev INTEGER NOT NULL,
  device TEXT, person TEXT NOT NULL,
  fam INTEGER NOT NULL, lost INTEGER NOT NULL, trash INTEGER NOT NULL,
  kept_at INTEGER NOT NULL, files INTEGER NOT NULL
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

-- 預かったファイルと、送りかけのファイル。中身はデータベースの外に、name の名前で置く。
-- 同じ ID でも、送った人ごとに分ける。ID がもう使われていることを、ほかの人に教えないため
CREATE TABLE files (
  n INTEGER PRIMARY KEY,
  group_id TEXT NOT NULL, id TEXT NOT NULL, person TEXT NOT NULL,
  size INTEGER NOT NULL,
  hash TEXT,                  -- 全部届いて確認できるまでは NULL
  name TEXT NOT NULL UNIQUE,
  done INTEGER NOT NULL,
  at INTEGER NOT NULL,        -- 送りかけなら、最後に届いた時。預かったものなら、届いた時か、最後に使われた時
  UNIQUE (group_id, id, person)
);

-- 送りかけのファイルの、届いてディスクに書き切った部分
CREATE TABLE parts (file INTEGER NOT NULL, part INTEGER NOT NULL, hash TEXT NOT NULL, PRIMARY KEY (file, part)) WITHOUT ROWID;

-- どの版（件と ver）が、どのファイルを使うか。中身がサーバーにないものは file が NULL
CREATE TABLE uses (
  group_id TEXT NOT NULL, item TEXT NOT NULL, ver TEXT NOT NULL, pos INTEGER NOT NULL,
  id TEXT NOT NULL, size INTEGER NOT NULL, hash TEXT NOT NULL, file INTEGER,
  PRIMARY KEY (group_id, item, ver, pos)
) WITHOUT ROWID;
CREATE INDEX uses_file ON uses(file);

-- ディスクにあるが、files にないもの。due = 1 なら、すぐ消す。
-- 0 なら、控えから戻して記録だけが失われたもの。端末が送り直した件が使っていれば files に戻し、30日たったら消す
CREATE TABLE strays (
  name TEXT PRIMARY KEY, whole INTEGER NOT NULL, size INTEGER NOT NULL, till INTEGER NOT NULL, due INTEGER NOT NULL
) WITHOUT ROWID;
