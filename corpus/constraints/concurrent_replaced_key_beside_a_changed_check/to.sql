-- The changed checks are back before the first build commits, also one that shares a column with the new key.
CREATE TABLE a (id int, y int CONSTRAINT a_key UNIQUE, CONSTRAINT z_ck CHECK (y >= 0));
CREATE TABLE b (y int NOT NULL, CONSTRAINT b_ck CHECK (y >= 0));
CREATE DOMAIN d AS int CONSTRAINT d_ck CHECK (VALUE >= 0);
