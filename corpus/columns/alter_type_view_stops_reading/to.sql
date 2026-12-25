CREATE TABLE t (id bigint, n int);
CREATE TABLE u (m int);
CREATE VIEW v AS SELECT t.n FROM t, u WHERE t.n > u.m;
