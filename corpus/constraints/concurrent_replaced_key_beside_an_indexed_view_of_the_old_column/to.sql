-- The view goes and comes back after the build, and its index with it.
CREATE TABLE t (id bigint, y int NOT NULL CONSTRAINT t_key UNIQUE);
CREATE TABLE one (n int);
CREATE MATERIALIZED VIEW m AS SELECT t.id FROM t, one;
CREATE UNIQUE INDEX m_id ON m (id);
