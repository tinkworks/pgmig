-- The type change of p reaches p1, so it waits for the foreign key p1 has of its own.
CREATE TABLE r (k int, j int NOT NULL CONSTRAINT r_key UNIQUE);
CREATE TABLE p (id int NOT NULL, k text NOT NULL) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10);
