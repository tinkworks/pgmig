-- pgmig:data sync public.t key (id)
-- pgmig:data upsert public.o key (id)
CREATE TABLE t (id int, k int, PRIMARY KEY (id, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE o (
    id int,
    region int,
    base int,
    t_id int GENERATED ALWAYS AS (base + 1) STORED,
    t_k int,
    FOREIGN KEY (t_id, t_k) REFERENCES t_2 (id, k)
) PARTITION BY LIST (region);
CREATE TABLE o_1 PARTITION OF o FOR VALUES IN (1);
CREATE TABLE o_2 (id int, region int, base int, t_id int GENERATED ALWAYS AS (base + 2) STORED, t_k int);
ALTER TABLE o ATTACH PARTITION o_2 FOR VALUES IN (2);
INSERT INTO t VALUES (2, 2);
INSERT INTO o (id, region, base, t_k) VALUES (1, 2, 0, 2);
