-- pgmig:data sync public.p
-- pgmig:data sync public.t
CREATE TABLE p (id int PRIMARY KEY);
CREATE TABLE t (id int PRIMARY KEY);
CREATE TABLE o (
    id int PRIMARY KEY,
    p_id int REFERENCES p (id) ON DELETE CASCADE,
    t_id int REFERENCES t (id)
);
INSERT INTO p VALUES (2);
INSERT INTO t VALUES (2);
