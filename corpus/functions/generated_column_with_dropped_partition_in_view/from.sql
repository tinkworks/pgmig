-- The view stops reading the partition once the materialized view it reads instead is there, which holds the new
-- values: the drop cannot go before the UPDATE.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (100) TO (200);
CREATE VIEW v AS SELECT n, g FROM p2;
INSERT INTO p (id, n) SELECT 100 * k + i, i FROM generate_series(0, 1) k, generate_series(0, 19) i;
