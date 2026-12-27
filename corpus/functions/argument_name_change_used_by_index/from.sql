CREATE TABLE t (id int PRIMARY KEY, n int);
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE INDEX t_f ON t (f(n));
INSERT INTO t SELECT i, i FROM generate_series(1, 5000) i;
