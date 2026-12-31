-- The foreign key to p refuses SET UNLOGGED on its partition too.
CREATE TABLE b (id int, k text NOT NULL, PRIMARY KEY (id, k));
CREATE TABLE p (id int, k int NOT NULL, CONSTRAINT p_key PRIMARY KEY (id, k)) PARTITION BY RANGE (id);
CREATE UNLOGGED TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10);
CREATE TABLE c (p_id int);
