-- SET EXPRESSION computes the values itself, so it follows the function its new expression calls.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE t (n int, g int GENERATED ALWAYS AS (f(n)) STORED);
CREATE UNIQUE INDEX t_g ON t (g);
INSERT INTO t (n) SELECT i FROM generate_series(0, 19) i;
