CREATE TABLE t (a int CONSTRAINT x NOT NULL, b int CONSTRAINT y NOT NULL);
-- The names move on to other columns: one from a column that goes, one from a column that can be null.
CREATE TABLE u (gone int CONSTRAINT w NOT NULL, loose int CONSTRAINT z NOT NULL, a int NOT NULL);
INSERT INTO t VALUES (1, 2);
INSERT INTO u VALUES (1, 2, 3);
