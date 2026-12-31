-- pgmig:rename table public.old_t t
-- pgmig:rename column public.t.old_id id
-- pgmig:data upsert public.t key (id)
CREATE TABLE t (id int NOT NULL, k int NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE s PARTITION OF t FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (k);
CREATE TABLE s_3 PARTITION OF s FOR VALUES FROM (-50) TO (50);
CREATE TABLE s_2 PARTITION OF s FOR VALUES FROM (50) TO (100);
CREATE TABLE r_new PARTITION OF t FOR VALUES FROM (100) TO (300);
INSERT INTO t VALUES (1, 10), (2, 60), (101, 20);
