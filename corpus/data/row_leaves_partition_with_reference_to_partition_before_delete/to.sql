-- pgmig:data sync public.t key (id)
-- pgmig:data upsert public.o key (id)
CREATE TABLE t (id int, k int, PRIMARY KEY (id, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE o (id int, region int, t_id int, t_k int) PARTITION BY LIST (region);
CREATE TABLE o_1 PARTITION OF o FOR VALUES IN (1);
CREATE TABLE o_2 PARTITION OF o FOR VALUES IN (2);
ALTER TABLE o_1 ADD FOREIGN KEY (t_id, t_k) REFERENCES t_2 (id, k);
INSERT INTO t VALUES (3, 2);
INSERT INTO o VALUES (1, 2, 1, 2);
