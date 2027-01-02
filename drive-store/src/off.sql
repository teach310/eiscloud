-- 版2で足したもの。schema.sql と同じく、あとから書き換えない（開くときに、作った文をそのまま比べる）

-- オフのフォルダの件と、その段階（eisdrive::off::Stage）
CREATE TABLE offs (
  space INTEGER NOT NULL REFERENCES spaces,
  id TEXT NOT NULL,
  stage INTEGER NOT NULL,
  PRIMARY KEY (space, id)
) STRICT, WITHOUT ROWID;
