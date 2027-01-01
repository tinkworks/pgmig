-- pgmig:data sync public.t key (id)
-- pgmig:data sync public.g
CREATE TABLE t (id int, k int, PRIMARY KEY (id, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE g (id int PRIMARY KEY);
CREATE TABLE p (id int PRIMARY KEY, g_id int REFERENCES g (id) ON DELETE CASCADE);
CREATE TABLE o (
    id int PRIMARY KEY,
    p_id int DEFAULT 3 REFERENCES p (id) ON DELETE SET DEFAULT,
    k int,
    FOREIGN KEY (p_id, k) REFERENCES t_2 (id, k)
);
INSERT INTO t VALUES (3, 2);
INSERT INTO g VALUES (2);
