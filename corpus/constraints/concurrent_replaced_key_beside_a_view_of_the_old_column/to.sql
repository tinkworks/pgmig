-- The type of id changes after the old key goes, so the view goes and comes back after the build.
CREATE TABLE t (id bigint, y int NOT NULL CONSTRAINT t_key UNIQUE);
CREATE VIEW v AS SELECT id FROM t;
