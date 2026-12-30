-- The new values of g are not unique, so its old key goes first. The key of u keeps the plain
-- statements: its index could only be built after that.
CREATE TABLE t (id int, a int, b int, g int GENERATED ALWAYS AS (b) STORED, CONSTRAINT t_key UNIQUE (id));
CREATE TABLE u (id int, a int, b int, g int GENERATED ALWAYS AS (b) STORED, CONSTRAINT u_key UNIQUE (g, id));
