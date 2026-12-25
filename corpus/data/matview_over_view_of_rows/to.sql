-- pgmig:data sync public.t
CREATE TABLE t (code text PRIMARY KEY, label text);
CREATE VIEW labels AS SELECT label FROM t;
CREATE MATERIALIZED VIEW stored AS SELECT label FROM labels;
INSERT INTO t VALUES ('a', 'after');
