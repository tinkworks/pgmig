CREATE TABLE t (id bigint, n int);
CREATE VIEW v AS SELECT n FROM t WHERE n > 0;
