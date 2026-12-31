-- pgmig:data upsert public.t
-- pgmig:data upsert public.o
CREATE TABLE t (id int PRIMARY KEY, label text) PARTITION BY RANGE (id);
CREATE TABLE t_3 PARTITION OF t FOR VALUES FROM (0) TO (200);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (200) TO (300);
CREATE TABLE o (id int PRIMARY KEY, t_id int REFERENCES t (id));
INSERT INTO t VALUES (1, 'a'), (201, 'b'), (202, 'new');
INSERT INTO o VALUES (1, 202), (2, 1);
