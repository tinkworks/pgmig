-- The declared row of p waits for the attach of p2, and that for the UPDATE of p2, which then goes before the row.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
CREATE TABLE p2 (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED);
INSERT INTO p (id, n) VALUES (1, 1);
INSERT INTO p2 (id, n) VALUES (101, 1);
