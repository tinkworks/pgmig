CREATE TABLE t (id int PRIMARY KEY, price numeric(10,2));
CREATE TABLE u (id bigint PRIMARY KEY, t_id int);
CREATE VIEW v AS SELECT u.id, t.price FROM u JOIN t ON t.id = u.t_id;
