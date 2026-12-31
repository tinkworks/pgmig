-- The view would be gone while the index of y builds, as id changes after the old key goes: plain.
-- Two tables in the view: every server version then prints the columns with their table.
CREATE TABLE t (id bigint, y bigint NOT NULL CONSTRAINT t_key UNIQUE);
CREATE TABLE one (n int);
CREATE VIEW v AS SELECT t.id, t.y FROM t, one;
