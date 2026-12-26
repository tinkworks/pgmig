-- The UPDATE of the partitioned table reaches the tables the plan attaches, after or before their own.
CREATE FUNCTION f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE p (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (100);
CREATE TABLE p2 (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED);
CREATE UNIQUE INDEX p2_g ON p2 (g);
CREATE TABLE p3 (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED);
ALTER TABLE p3 REPLICA IDENTITY NOTHING;
CREATE TABLE p4 (id int NOT NULL, n int, g int GENERATED ALWAYS AS (f(n)) STORED) PARTITION BY RANGE (id);
CREATE TABLE p4a PARTITION OF p4 FOR VALUES FROM (300) TO (350);
CREATE TABLE p5 (id int NOT NULL, n int);
CREATE UNIQUE INDEX p5_id ON p5 (id);
ALTER TABLE p5 REPLICA IDENTITY USING INDEX p5_id;
INSERT INTO p (id, n) SELECT i, i FROM generate_series(0, 19) i;
INSERT INTO p2 (id, n) SELECT 100 + i, i FROM generate_series(0, 19) i;
INSERT INTO p3 (id, n) SELECT 200 + i, i FROM generate_series(0, 19) i;
INSERT INTO p4 (id, n) SELECT 300 + i, i FROM generate_series(0, 19) i;
INSERT INTO p5 (id, n) SELECT 400 + i, i FROM generate_series(0, 19) i;
