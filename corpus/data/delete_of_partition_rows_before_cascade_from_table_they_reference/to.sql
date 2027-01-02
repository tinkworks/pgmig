-- pgmig:data sync public.p
-- pgmig:data sync public.t key (id)
CREATE TABLE p (id int PRIMARY KEY);
CREATE TABLE t (id int, k int, p_id int, PRIMARY KEY (id, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
ALTER TABLE t_2 ADD FOREIGN KEY (p_id) REFERENCES p (id);
CREATE TABLE o (
    id int PRIMARY KEY,
    p_id int REFERENCES p (id) ON DELETE CASCADE,
    t_id int,
    t_k int,
    FOREIGN KEY (t_id, t_k) REFERENCES t (id, k)
);
INSERT INTO p VALUES (2);
INSERT INTO t VALUES (2, 2, 2);
