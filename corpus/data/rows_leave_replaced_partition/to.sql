-- pgmig:data upsert public.t
-- pgmig:data upsert public.o
CREATE TABLE t (id int PRIMARY KEY) PARTITION BY RANGE (id);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);
CREATE TABLE o (id int PRIMARY KEY, t_id int REFERENCES t (id));
INSERT INTO t VALUES (101);
INSERT INTO o VALUES (1, 101);
