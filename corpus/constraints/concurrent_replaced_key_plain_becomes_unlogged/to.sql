-- The key of p keeps the plain statements, as its column changes type, and waits for the index of b.
CREATE TABLE b (id int, k text NOT NULL, PRIMARY KEY (id, k));
CREATE UNLOGGED TABLE p (id bigint, k int NOT NULL, PRIMARY KEY (id, k));
CREATE TABLE c (p_id int);
