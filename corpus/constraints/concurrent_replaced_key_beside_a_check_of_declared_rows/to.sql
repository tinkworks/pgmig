-- The check of a comes back after its rows, and those wait for its key to go: no key is built concurrently.
CREATE TABLE a (id int, y int CONSTRAINT a_key UNIQUE, CONSTRAINT a_ck CHECK (y >= 0));
CREATE TABLE b (id int, y int CONSTRAINT b_key UNIQUE);
-- pgmig:data sync public.a key (id)
INSERT INTO a VALUES (1, 0);
