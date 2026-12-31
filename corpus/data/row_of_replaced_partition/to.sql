-- pgmig:data upsert public.t key (id)
CREATE TABLE t (id int NOT NULL, k int NOT NULL) PARTITION BY RANGE (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (0) TO (200);
INSERT INTO t VALUES (1, 10);
