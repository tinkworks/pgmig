-- pgmig:data upsert public.t (k) key (id)
CREATE TABLE t (id int NOT NULL, k int NOT NULL, note text) PARTITION BY RANGE (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);
CREATE VIEW v AS SELECT count(*) FROM t_2;
INSERT INTO t VALUES (1, 110, NULL);
