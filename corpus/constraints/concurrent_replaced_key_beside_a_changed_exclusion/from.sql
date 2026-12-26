CREATE TABLE a (id int CONSTRAINT a_key UNIQUE, y int);
CREATE TABLE b (x int, y int, CONSTRAINT b_excl EXCLUDE (x WITH =));
CREATE TABLE c (id int CONSTRAINT c_key UNIQUE, x int, CONSTRAINT c_excl EXCLUDE (x WITH =));
