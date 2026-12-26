-- The view goes for the type change that the build needs, and is back before the build commits.
-- Two tables in the view: every server version then prints the columns with their table.
CREATE TABLE t (id int, y bigint NOT NULL CONSTRAINT t_key UNIQUE);
CREATE TABLE one (n int);
CREATE VIEW v AS SELECT t.id, t.y FROM t, one;
COMMENT ON VIEW v IS 'ids';
