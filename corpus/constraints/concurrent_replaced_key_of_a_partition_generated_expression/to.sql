-- The new values of g are not unique in p1, so its old key goes first. The key of p2 keeps the plain
-- statements: only the new values of g are unique there, and those come after the index of p1.
CREATE TABLE p (id int NOT NULL, a int, b int, g int GENERATED ALWAYS AS (b) STORED) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p (CONSTRAINT p1_key UNIQUE (id)) FOR VALUES FROM (0) TO (10);
CREATE TABLE p2 PARTITION OF p (CONSTRAINT p2_key UNIQUE (g)) FOR VALUES FROM (10) TO (20);
