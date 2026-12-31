-- The new key of a waits for its declared rows. The old one does not go before the index of b is built.
-- pgmig:data sync public.a
CREATE TABLE a (id int, k text NOT NULL, PRIMARY KEY (id, k));
INSERT INTO a VALUES (1, 'x'), (1, 'y');
CREATE TABLE b (id int, k text NOT NULL, PRIMARY KEY (id, k));
