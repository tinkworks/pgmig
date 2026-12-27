CREATE TABLE t (id int PRIMARY KEY, n int);
CREATE FUNCTION inner_f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE FUNCTION outer_f(x int) RETURNS int LANGUAGE sql IMMUTABLE RETURN inner_f(x);
CREATE INDEX t_f ON t (outer_f(n));
INSERT INTO t SELECT i, i FROM generate_series(1, 5000) i;
