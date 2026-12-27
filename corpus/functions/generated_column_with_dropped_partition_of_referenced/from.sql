-- The foreign key that stays has the partition detached before its drop, and both go before the UPDATE, which the
-- parent's own key waits for.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int PRIMARY KEY, n int, g int GENERATED ALWAYS AS (f(n)) STORED, CONSTRAINT p_key UNIQUE (id, g)) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (100) TO (200);
CREATE UNIQUE INDEX p2_g ON p2 (g);
CREATE TABLE o (p_id int CONSTRAINT o_p_fkey REFERENCES p (id));
INSERT INTO p (id, n) SELECT 100 * k + i, i FROM generate_series(0, 1) k, generate_series(0, 19) i;
INSERT INTO o VALUES (1), (2);
