-- The materialized view and its index are back before the build commits.
CREATE TABLE t (id int, y bigint NOT NULL CONSTRAINT t_key UNIQUE);
CREATE MATERIALIZED VIEW m AS SELECT id, y FROM t;
CREATE UNIQUE INDEX m_id ON m (id);
