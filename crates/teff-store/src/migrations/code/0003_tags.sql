-- code/0003_tags: where each SOT tag stands in the files of a view.

CREATE TABLE tags (
  view INTEGER NOT NULL DEFAULT 0,
  path TEXT NOT NULL,
  line INTEGER NOT NULL,
  tag TEXT NOT NULL,
  PRIMARY KEY (view, path, line, tag)
) WITHOUT ROWID;
CREATE INDEX tags_tag ON tags(view, tag);
