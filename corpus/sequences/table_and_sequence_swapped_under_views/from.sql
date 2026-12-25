CREATE TABLE a (last_value bigint);
CREATE SEQUENCE b;
CREATE VIEW reads_a AS SELECT last_value FROM a;
CREATE VIEW reads_b AS SELECT last_value FROM b;
