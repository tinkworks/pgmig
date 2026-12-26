-- A foreign key over the very column of the key it uses: the foreign key goes first, whatever the names.
CREATE TABLE t10 (id6 bigint NOT NULL);
-- The keys of two tables that reference each other.
CREATE TABLE a (id int NOT NULL);
CREATE TABLE b (id int NOT NULL);
