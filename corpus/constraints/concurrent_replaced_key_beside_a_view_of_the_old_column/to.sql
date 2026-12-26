-- The type of id changes after the old key goes, so the view goes and comes back after the build.
-- Two tables in the view: every server version then prints the columns with their table.
CREATE TABLE t (id bigint, y int NOT NULL CONSTRAINT t_key UNIQUE);
CREATE TABLE one (n int);
CREATE VIEW v AS SELECT t.id FROM t, one;
