-- pgmig:data sync public.t key (id)
-- pgmig:data sync public.o
CREATE TABLE t (id int, k int, PRIMARY KEY (id, k)) PARTITION BY RANGE (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);
CREATE TABLE o (id int PRIMARY KEY, t_id int, t_k int, FOREIGN KEY (t_id, t_k) REFERENCES t_2 (id, k));
INSERT INTO t VALUES (1, 120), (2, 110), (3, 130);
INSERT INTO o VALUES (1, 1, 120);
