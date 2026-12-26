-- The new exclusion constraint of b is there before the builds. That of c goes with the old key, for the new one.
CREATE TABLE a (id int, y int CONSTRAINT a_key UNIQUE);
CREATE TABLE b (x int, y int, CONSTRAINT b_excl EXCLUDE (y WITH =, x WITH =));
CREATE TABLE c (id int, x int CONSTRAINT c_key UNIQUE);
