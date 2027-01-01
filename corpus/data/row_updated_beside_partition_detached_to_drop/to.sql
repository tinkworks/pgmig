-- pgmig:data upsert public.p (k) key (id)
CREATE FUNCTION f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int NOT NULL, k int NOT NULL, note text, c bigint DEFAULT f(1)) PARTITION BY RANGE (k);
-- p_1 goes before the function its index calls, so before the new column, which the update follows. The row is in p_3.
CREATE TABLE p_2 PARTITION OF p FOR VALUES FROM (10) TO (20);
CREATE TABLE p_3 PARTITION OF p FOR VALUES FROM (20) TO (30);
CREATE VIEW v AS SELECT count(*) AS n FROM p_2;
INSERT INTO p (id, k) VALUES (1, 15);
