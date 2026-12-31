-- The key of a partitioned table keeps the plain statements, after the index of b is built.
CREATE TABLE a (id int, k int NOT NULL, PRIMARY KEY (id, k)) PARTITION BY RANGE (id);
CREATE TABLE a1 PARTITION OF a FOR VALUES FROM (0) TO (10);
CREATE TABLE b (id int, k text NOT NULL, PRIMARY KEY (id, k));
