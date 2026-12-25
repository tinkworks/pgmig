CREATE TYPE e AS ENUM ('a', 'b');
CREATE TABLE x (id int, k e);
CREATE TABLE y (id int, k e);
CREATE TABLE z (id int);
CREATE VIEW v AS SELECT x.id FROM x, z;
CREATE VIEW kept AS SELECT x.id FROM x, z;
