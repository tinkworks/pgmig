CREATE TABLE one (n integer);
CREATE TABLE a (last_value bigint);
CREATE SEQUENCE b;
CREATE VIEW reads_a AS SELECT a.last_value FROM a, one;
CREATE VIEW reads_b AS SELECT b.last_value FROM b, one;
