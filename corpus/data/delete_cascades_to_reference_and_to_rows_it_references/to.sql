-- pgmig:data sync public.p
-- pgmig:data sync public.t
CREATE TABLE p (id int PRIMARY KEY);
CREATE TABLE z (id int PRIMARY KEY, p_id int REFERENCES p (id) ON DELETE CASCADE);
CREATE TABLE t (id int PRIMARY KEY, z_id int REFERENCES z (id) ON DELETE CASCADE);
CREATE TABLE o (
    id int PRIMARY KEY,
    p_id int REFERENCES p (id) ON DELETE CASCADE,
    t_id int REFERENCES t (id)
);
INSERT INTO p VALUES (2);
INSERT INTO z VALUES (2, 2);
INSERT INTO t VALUES (2, 2);
