-- save_file の書きかけ。to と同じフォルダの、この名前のファイル。片づけで消すのは、ここにある名前だけ
CREATE TABLE saving (
  temp TEXT PRIMARY KEY,     -- 書きかけの名前
  path BLOB NOT NULL,        -- 受け取る先（to）
  group_id TEXT NOT NULL,
  id TEXT NOT NULL,
  size INTEGER NOT NULL,
  hash TEXT NOT NULL,
  done INTEGER NOT NULL,     -- 全部そろった。付けたあとは、二度と書かない（to と同じ中身を指すかもしれない）
  at INTEGER NOT NULL        -- 作った時刻
) STRICT;
CREATE INDEX saving_path ON saving (path);
-- files に足した列。番号1の記録も、ないところから作る記録も、ここを通るので、列の並びは同じになる
ALTER TABLE files ADD COLUMN given INTEGER NOT NULL DEFAULT 0; -- give_file で渡した。サーバーが預かるまで消さない
ALTER TABLE files ADD COLUMN unseen INTEGER; -- given の行のまとまりが見えなくなったと気づいた時。見えていれば空
