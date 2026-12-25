CREATE TABLE one (n integer);
CREATE TABLE u (id int GENERATED ALWAYS AS IDENTITY);
CREATE VIEW kept AS SELECT u_id_seq.last_value FROM u_id_seq, one;
