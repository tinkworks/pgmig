CREATE TABLE t (id int, n int);
CREATE TABLE u (m int);
CREATE VIEW v AS SELECT t.n FROM t, u WHERE t.id > u.m;
