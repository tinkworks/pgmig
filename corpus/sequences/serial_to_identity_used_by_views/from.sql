CREATE TABLE one (n integer);
CREATE TABLE t (id serial);
CREATE VIEW changed AS SELECT t_id_seq.last_value FROM t_id_seq, one;
CREATE VIEW kept AS SELECT t_id_seq.last_value FROM t_id_seq, one;
CREATE VIEW over AS SELECT kept.last_value FROM kept, one;
CREATE MATERIALIZED VIEW stored AS SELECT t_id_seq.last_value FROM t_id_seq, one;
COMMENT ON VIEW kept IS 'where the numbers are';
