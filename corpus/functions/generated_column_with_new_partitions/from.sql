-- The UPDATE reaches the new partitions, which have no replica identity (or not yet) when it runs.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
INSERT INTO p (id, n) SELECT i, i FROM generate_series(0, 19) i;
