CREATE TABLE t (id int CONSTRAINT t_key UNIQUE, y int NOT NULL);
CREATE TABLE one (n int);
CREATE VIEW v AS SELECT t.id, t.y FROM t, one;
COMMENT ON VIEW v IS 'ids';
