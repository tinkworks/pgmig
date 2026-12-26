-- a_view needs the new key (GROUP BY), and b_view needs a_view: both go and come back with the keys.
CREATE TABLE t (id int, k int NOT NULL, v bigint, PRIMARY KEY (id, k));
CREATE TABLE one (n int);
CREATE VIEW a_view AS SELECT t.v FROM t, one GROUP BY t.id, t.k;
CREATE VIEW b_view AS SELECT v FROM a_view;
