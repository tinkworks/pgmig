CREATE TABLE t (c integer);
CREATE INDEX i ON t (c) WHERE c > 1;
CREATE TABLE one (k int);
CREATE VIEW v AS SELECT t.c FROM t, one;
