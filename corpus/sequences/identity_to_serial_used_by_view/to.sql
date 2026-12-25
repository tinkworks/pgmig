CREATE TABLE one (n integer);
CREATE TABLE u (id serial);
CREATE VIEW kept AS SELECT u_id_seq.last_value FROM u_id_seq, one;
