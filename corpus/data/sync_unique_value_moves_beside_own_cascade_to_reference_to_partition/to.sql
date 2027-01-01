-- pgmig:data sync public.t key (id)
CREATE TABLE t (id int, k int, name text, PRIMARY KEY (id, k), UNIQUE (name, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE o (
    id int PRIMARY KEY,
    t_id int,
    t_k int,
    next_id int,
    FOREIGN KEY (t_id, t_k) REFERENCES t_2 (id, k) ON DELETE CASCADE,
    FOREIGN KEY (next_id, t_k) REFERENCES t_2 (id, k)
);
INSERT INTO t VALUES (2, 2, 'b'), (3, 2, 'a');
