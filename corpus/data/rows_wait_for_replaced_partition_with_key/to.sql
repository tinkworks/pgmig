-- pgmig:data sync public.x
-- pgmig:data upsert public.t
-- pgmig:data upsert public.o
CREATE TABLE x (id int PRIMARY KEY);
CREATE TABLE t (id int PRIMARY KEY) PARTITION BY RANGE (id);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (0) TO (100);
CREATE TABLE o (id int PRIMARY KEY, t_id int REFERENCES t (id));
INSERT INTO x VALUES (5);
INSERT INTO t VALUES (2);
INSERT INTO o VALUES (1, 2);
