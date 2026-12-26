-- The UPDATE would reach the partitions about to go: one has no replica identity, one a unique index of its own, and
-- one partitions of its own.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED, CONSTRAINT p_key UNIQUE (id, g)) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (100) TO (200);
CREATE TABLE p3 PARTITION OF p FOR VALUES FROM (200) TO (300);
CREATE UNIQUE INDEX p3_g ON p3 (g);
CREATE TABLE p4 PARTITION OF p FOR VALUES FROM (300) TO (400) PARTITION BY RANGE (id);
CREATE TABLE p4a PARTITION OF p4 (CONSTRAINT p4a_g_key UNIQUE (g)) FOR VALUES FROM (300) TO (350);
INSERT INTO p (id, n) SELECT 100 * k + i, i FROM generate_series(0, 3) k, generate_series(0, 19) i;
