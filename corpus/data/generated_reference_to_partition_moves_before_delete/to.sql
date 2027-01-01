-- pgmig:data sync public.t key (id)
-- pgmig:data upsert public.o
CREATE TABLE t (id int, k int, PRIMARY KEY (id, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE o (
    id int PRIMARY KEY,
    base int,
    t_id int GENERATED ALWAYS AS (base + 1) STORED,
    t_k int,
    FOREIGN KEY (t_id, t_k) REFERENCES t_2 (id, k)
);
INSERT INTO t VALUES (3, 2);
INSERT INTO o (id, base, t_k) VALUES (1, 2, 2);
