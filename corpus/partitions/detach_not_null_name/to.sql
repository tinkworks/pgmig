CREATE TABLE p (id int NOT NULL, v text NOT NULL, w int) PARTITION BY RANGE (id);
CREATE TABLE c (id int NOT NULL, v text CONSTRAINT v_required NOT NULL, w int);
-- A partition's own, which its parent does not have.
CREATE TABLE d (id int NOT NULL, v text NOT NULL, w int CONSTRAINT w_required NOT NULL);
ALTER TABLE p ATTACH PARTITION d FOR VALUES FROM (10) TO (20);
