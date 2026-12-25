CREATE TABLE u (id serial);
CREATE VIEW kept AS SELECT last_value FROM u_id_seq;
