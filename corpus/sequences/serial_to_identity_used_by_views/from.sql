CREATE TABLE t (id serial);
CREATE VIEW changed AS SELECT last_value FROM t_id_seq;
CREATE VIEW kept AS SELECT last_value FROM t_id_seq;
CREATE VIEW over AS SELECT last_value FROM kept;
CREATE MATERIALIZED VIEW stored AS SELECT last_value FROM t_id_seq;
COMMENT ON VIEW kept IS 'where the numbers are';
