CREATE TABLE t (a int, b int, CONSTRAINT t_a_key UNIQUE NULLS NOT DISTINCT (a) INCLUDE (b));
-- Another name, and deferrable.
CREATE TABLE d (a int, b int, CONSTRAINT d_new UNIQUE (a, b) DEFERRABLE INITIALLY DEFERRED);
