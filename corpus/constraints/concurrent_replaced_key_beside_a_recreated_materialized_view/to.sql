-- The materialized view and its index are back before the build commits.
-- Two tables in the view: every server version then prints the columns with their table.
CREATE TABLE t (id int, y bigint NOT NULL CONSTRAINT t_key UNIQUE);
CREATE TABLE one (n int);
CREATE MATERIALIZED VIEW m AS SELECT t.id, t.y FROM t, one;
CREATE UNIQUE INDEX m_id ON m (id);
