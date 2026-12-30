CREATE TABLE t (c text);
CREATE INDEX i ON t (c) WHERE c > '1';
CREATE TABLE one (k int);
-- Two tables: every server version then prints the columns with their table.
CREATE VIEW v AS SELECT t.c FROM t, one;
