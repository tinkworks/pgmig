-- DROP NOT NULL on p waits for the key of p1 to go: Postgres refuses it for a column of the replica identity.
CREATE TABLE p (id int, k int NOT NULL) PARTITION BY RANGE (k);
CREATE TABLE p1 PARTITION OF p (CONSTRAINT p1_key UNIQUE (k)) FOR VALUES FROM (0) TO (10);
