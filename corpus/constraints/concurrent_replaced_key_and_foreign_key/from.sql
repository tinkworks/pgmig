CREATE TABLE p (id int PRIMARY KEY, code text NOT NULL, a int);
CREATE INDEX p_old_idx ON p (a);
CREATE TABLE c (p_id int CONSTRAINT c_p_id_fkey REFERENCES p (id));
