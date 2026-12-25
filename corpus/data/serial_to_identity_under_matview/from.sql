CREATE TABLE one (n integer);
CREATE TABLE t (id serial, code text PRIMARY KEY);
CREATE MATERIALIZED VIEW stored AS SELECT t_id_seq.last_value FROM t_id_seq, one;
INSERT INTO t (code) VALUES ('a');
