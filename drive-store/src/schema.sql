-- 手元の記録の形。変えたら lib.rs の VERSION を上げ、前の形から移す。
-- 開くときに、作った文をそのまま比べる。CREATE の中のコメントや空白を変えるだけでも、前の記録は開けなくなる。
-- space は 0 が「自分だけ」、1 が「家族」。u64 の番号は、ビットをそのまま INTEGER にする（並べたり、範囲で比べたりしない）

CREATE TABLE spaces (
  space INTEGER PRIMARY KEY,
  -- そろえるフォルダのディスクの番号とフォルダの番号、この端末の番号。まだ決めていなければ、3つとも NULL
  device INTEGER,
  ino INTEGER,
  terminal INTEGER,
  -- 控えを進めた回数
  count INTEGER NOT NULL,
  -- Gate::last。戻さない
  last INTEGER NOT NULL,
  holding INTEGER
) STRICT;
INSERT INTO spaces (space, count, last) VALUES (0, 0, 0), (1, 0, 0);

-- 控え（state::Row）
CREATE TABLE rows (
  space INTEGER NOT NULL REFERENCES spaces,
  id TEXT NOT NULL,
  kind INTEGER NOT NULL,
  name TEXT NOT NULL,
  parent TEXT,
  place INTEGER NOT NULL,
  content INTEGER NOT NULL,
  past BLOB NOT NULL,
  made INTEGER NOT NULL,
  mtime INTEGER NOT NULL,
  exec INTEGER NOT NULL,
  blob_file TEXT,
  blob_hash BLOB,
  blob_size INTEGER,
  spot_parent TEXT,
  spot_name TEXT NOT NULL,
  ino INTEGER NOT NULL,
  size INTEGER NOT NULL,
  spot_mtime INTEGER NOT NULL,
  ctime INTEGER NOT NULL,
  seen INTEGER NOT NULL,
  mine INTEGER NOT NULL,
  again INTEGER NOT NULL,
  confirmed INTEGER NOT NULL,
  sent_at INTEGER NOT NULL,
  fixes INTEGER NOT NULL,
  fixes_at INTEGER NOT NULL,
  PRIMARY KEY (space, id)
) STRICT, WITHOUT ROWID;

-- これからすること。AUTOINCREMENT で、全部消えたあとも番号を使い回さない
CREATE TABLE records (
  no INTEGER PRIMARY KEY AUTOINCREMENT,
  space INTEGER NOT NULL REFERENCES spaces,
  note TEXT NOT NULL,
  step BLOB NOT NULL
) STRICT;

-- old/ に残したもの
CREATE TABLE olds (
  space INTEGER NOT NULL REFERENCES spaces,
  name TEXT NOT NULL,
  hash BLOB,
  ino INTEGER NOT NULL,
  size INTEGER NOT NULL,
  mtime INTEGER NOT NULL,
  ctime INTEGER NOT NULL,
  id TEXT,
  at INTEGER NOT NULL,
  was TEXT NOT NULL,
  restore INTEGER NOT NULL,
  PRIMARY KEY (space, name)
) STRICT, WITHOUT ROWID;

-- 質問の状態（gate::Gate）
CREATE TABLE questions (
  space INTEGER NOT NULL REFERENCES spaces,
  topic INTEGER NOT NULL,
  no INTEGER NOT NULL,
  at INTEGER NOT NULL,
  files INTEGER NOT NULL,
  bytes INTEGER NOT NULL,
  folder TEXT,
  examples BLOB NOT NULL,
  PRIMARY KEY (space, topic)
) STRICT, WITHOUT ROWID;
CREATE TABLE question_ids (
  space INTEGER NOT NULL,
  topic INTEGER NOT NULL,
  id TEXT NOT NULL,
  mark TEXT,
  PRIMARY KEY (space, topic, id),
  FOREIGN KEY (space, topic) REFERENCES questions ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE TABLE answers (
  space INTEGER NOT NULL REFERENCES spaces,
  topic INTEGER NOT NULL,
  id TEXT NOT NULL,
  mark TEXT,
  answer INTEGER NOT NULL,
  PRIMARY KEY (space, topic, id)
) STRICT, WITHOUT ROWID;
CREATE TABLE passed (
  space INTEGER NOT NULL REFERENCES spaces,
  topic INTEGER NOT NULL,
  id TEXT NOT NULL,
  at INTEGER NOT NULL,
  bytes INTEGER NOT NULL,
  PRIMARY KEY (space, topic, id)
) STRICT, WITHOUT ROWID;
CREATE TABLE since (
  space INTEGER NOT NULL REFERENCES spaces,
  topic INTEGER NOT NULL,
  id TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (space, topic, id)
) STRICT, WITHOUT ROWID;
CREATE TABLE owed (
  space INTEGER NOT NULL REFERENCES spaces,
  mark TEXT NOT NULL,
  PRIMARY KEY (space, mark)
) STRICT, WITHOUT ROWID;
