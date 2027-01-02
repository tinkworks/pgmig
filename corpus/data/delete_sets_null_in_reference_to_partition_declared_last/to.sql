-- pgmig:data sync public.p
-- pgmig:data sync public.t key (id)
-- pgmig:data upsert public.o
CREATE TABLE t (id int, k int, PRIMARY KEY (id, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE p (k int PRIMARY KEY);
CREATE TABLE o (
    id int PRIMARY KEY,
    t_id int,
    k int REFERENCES p (k) ON DELETE SET NULL,
    note text,
    FOREIGN KEY (t_id, k) REFERENCES t_2 (id, k)
);
INSERT INTO p VALUES (3);
INSERT INTO o VALUES (2, NULL, NULL, 'y');
