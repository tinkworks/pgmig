-- pgmig:data sync public.x
-- pgmig:data upsert public.t key (id)
CREATE TABLE x (id int PRIMARY KEY);
CREATE TABLE t (id int NOT NULL, k int NOT NULL) PARTITION BY RANGE (k);
-- t_1 goes before the row of x that it references, so not after the rows of t.
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);
INSERT INTO x VALUES (5);
INSERT INTO t VALUES (2, 120);
