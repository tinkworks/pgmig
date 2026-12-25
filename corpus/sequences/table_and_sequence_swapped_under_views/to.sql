CREATE TABLE one (n integer);
CREATE SEQUENCE a;
CREATE TABLE b (last_value bigint);
CREATE VIEW reads_a AS SELECT a.last_value FROM a, one;
CREATE VIEW reads_b AS SELECT b.last_value FROM b, one;
