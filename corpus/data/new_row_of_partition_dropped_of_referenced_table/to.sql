-- pgmig:data upsert public.t
-- pgmig:data upsert public.o
CREATE TABLE t (id int PRIMARY KEY) PARTITION BY RANGE (id);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
CREATE TABLE o (id int PRIMARY KEY, t_id int REFERENCES t (id));
INSERT INTO t VALUES (3), (500);
INSERT INTO o VALUES (1, 3);
