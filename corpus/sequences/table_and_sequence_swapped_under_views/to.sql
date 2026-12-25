CREATE SEQUENCE a;
CREATE TABLE b (last_value bigint);
CREATE VIEW reads_a AS SELECT last_value FROM a;
CREATE VIEW reads_b AS SELECT last_value FROM b;
