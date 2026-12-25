-- pgmig:data sync public.t
CREATE TABLE t (code text PRIMARY KEY, label text);
CREATE TABLE one (n integer);
CREATE VIEW labels AS SELECT label FROM t;
CREATE MATERIALIZED VIEW stored AS SELECT labels.label FROM labels, one;
INSERT INTO t VALUES ('a', 'after');
