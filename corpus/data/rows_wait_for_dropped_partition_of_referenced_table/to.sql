-- pgmig:data sync public.x
-- pgmig:data upsert public.t
CREATE TABLE x (id int PRIMARY KEY);
CREATE TABLE t (id int PRIMARY KEY, note text) PARTITION BY RANGE (id);
-- The updated row is in t_2, so t_1 can go before the row of x that it references.
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (100) TO (200);
CREATE TABLE o (id int PRIMARY KEY, t_id int REFERENCES t (id));
INSERT INTO x VALUES (5);
INSERT INTO t VALUES (101, 'c');
