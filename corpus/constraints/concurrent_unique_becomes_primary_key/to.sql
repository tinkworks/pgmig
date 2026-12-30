-- SET NOT NULL runs, and commits, before the build: it does not wait for the old key to go.
CREATE TABLE u (id int PRIMARY KEY);
-- DROP NOT NULL waits for the primary key to go; the column goes after the key too.
CREATE TABLE k (id int, CONSTRAINT k_id_key UNIQUE (id));
