-- pgmig:data sync public.t key (id)
-- pgmig:data upsert public.o
CREATE TABLE t (id int, k int, name text, PRIMARY KEY (id, k), UNIQUE (name, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE o (id int PRIMARY KEY, t_id int, t_k int, note text, FOREIGN KEY (t_id, t_k) REFERENCES t_2 (id, k));
INSERT INTO t VALUES (2, 2, 'b'), (3, 2, 'a');
INSERT INTO o VALUES (1, 2, 2, 'y');
