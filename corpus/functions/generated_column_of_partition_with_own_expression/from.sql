-- A partition with an expression of its own: the function only it calls, a column only it uses.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE FUNCTION h(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2';
CREATE TABLE p (id int, n int, m int, g int GENERATED ALWAYS AS (n * 2) STORED, k int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p (g GENERATED ALWAYS AS (f(n)) STORED) FOR VALUES FROM (0) TO (100);
CREATE UNIQUE INDEX p1_g ON p1 (g);
CREATE TABLE p2 PARTITION OF p (k GENERATED ALWAYS AS (h(m)) STORED) FOR VALUES FROM (100) TO (200);
INSERT INTO p (id, n, m) SELECT 100 * p + i, i, i FROM generate_series(0, 1) p, generate_series(0, 19) i;
