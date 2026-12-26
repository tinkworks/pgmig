CREATE TABLE t (id int, a int, b int, g int GENERATED ALWAYS AS (a) STORED, CONSTRAINT t_key UNIQUE (g));
CREATE TABLE u (id int, a int, b int, g int GENERATED ALWAYS AS (a) STORED, CONSTRAINT u_key UNIQUE (g));
INSERT INTO t VALUES (1, 1, 0), (2, 2, 0);
INSERT INTO u VALUES (1, 1, 0), (2, 2, 0);
