-- The new values of id are not unique, so the old keys of the partitions go before the type change of p.
-- The key of p21 keeps the plain statements: its index could only be built after that.
CREATE TABLE p (id int NOT NULL, k int NOT NULL) PARTITION BY RANGE (k);
CREATE TABLE p1 PARTITION OF p (CONSTRAINT p1_key UNIQUE (k)) FOR VALUES FROM (0) TO (10);
CREATE TABLE p2 PARTITION OF p FOR VALUES FROM (10) TO (20) PARTITION BY RANGE (k);
CREATE TABLE p21 PARTITION OF p2 (CONSTRAINT p21_key UNIQUE (id, k)) FOR VALUES FROM (10) TO (15);
