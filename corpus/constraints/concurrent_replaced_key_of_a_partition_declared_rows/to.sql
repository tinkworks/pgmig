-- The new row of p is one of p1, whose old key refuses it. The new key checks it, so it is added after.
CREATE TABLE p (id int NOT NULL, k int NOT NULL, PRIMARY KEY (k)) PARTITION BY RANGE (k);
CREATE TABLE p1 PARTITION OF p (CONSTRAINT p1_key UNIQUE (id, k)) FOR VALUES FROM (0) TO (10);
-- pgmig:data sync public.p
INSERT INTO p VALUES (1, 1), (1, 2);
