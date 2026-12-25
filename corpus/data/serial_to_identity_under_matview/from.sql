CREATE TABLE t (id serial, code text PRIMARY KEY);
CREATE MATERIALIZED VIEW stored AS SELECT last_value FROM t_id_seq;
INSERT INTO t (code) VALUES ('a');
