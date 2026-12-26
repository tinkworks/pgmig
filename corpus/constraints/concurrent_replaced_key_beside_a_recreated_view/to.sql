-- The view goes for the type change that the build needs, and is back before the build commits.
CREATE TABLE t (id int, y bigint NOT NULL CONSTRAINT t_key UNIQUE);
CREATE VIEW v AS SELECT id, y FROM t;
COMMENT ON VIEW v IS 'ids';
