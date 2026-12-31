-- The new key is added before the old one goes: the replica identity moves to it in between.
CREATE TABLE s (a int NOT NULL, b int NOT NULL, CONSTRAINT s_b UNIQUE (b));
ALTER TABLE s REPLICA IDENTITY USING INDEX s_b;
