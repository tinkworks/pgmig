-- What a table lacks to be attached waits for its own UPDATE, the attach for that, and the UPDATE of its parent for the attach.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED, CONSTRAINT p_g CHECK (g > 0)) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
CREATE TABLE p2 (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED, CONSTRAINT p_g CHECK (g > 0));
CREATE TABLE p3 (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED);
CREATE TABLE a4 (id int, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p4a PARTITION OF a4 FOR VALUES FROM (300) TO (350);
CREATE UNIQUE INDEX p2_g ON p2 (g);
INSERT INTO p (id, n) SELECT i, i FROM generate_series(0, 19) i;
INSERT INTO p2 (id, n) SELECT 100 + i, i FROM generate_series(0, 19) i;
INSERT INTO p3 (id, n) SELECT 200 + i, i FROM generate_series(0, 19) i;
INSERT INTO a4 (id, n) SELECT 300 + i, i FROM generate_series(0, 19) i;
