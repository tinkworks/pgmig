-- pgmig:data sync public.t key (id)
-- pgmig:data sync public.p
CREATE TABLE t (id int, k int, name text, PRIMARY KEY (id, k), UNIQUE (name, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE p (k int PRIMARY KEY);
CREATE TABLE o (
    id int PRIMARY KEY,
    t_id int,
    k int REFERENCES p (k) ON DELETE SET NULL,
    FOREIGN KEY (t_id, k) REFERENCES t_2 (id, k)
);
INSERT INTO t VALUES (2, 2, 'b'), (3, 2, 'a');
INSERT INTO p VALUES (3);
