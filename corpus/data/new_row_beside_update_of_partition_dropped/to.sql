-- pgmig:data upsert public.t
CREATE TABLE t (id int PRIMARY KEY, note text) PARTITION BY RANGE (id);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
INSERT INTO t VALUES (3, 'new'), (500, 'changed');
