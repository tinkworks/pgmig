CREATE TABLE t (id int, n int);
CREATE VIEW v AS SELECT n FROM t WHERE id > 0;
