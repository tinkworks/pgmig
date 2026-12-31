-- The foreign key moves from a key that stays to a new one, so it goes with the old key.
CREATE TABLE r (a int CONSTRAINT r_a_key UNIQUE, b int CONSTRAINT r_key UNIQUE, c int);
CREATE TABLE t (x int CONSTRAINT t_fk REFERENCES r (b));
