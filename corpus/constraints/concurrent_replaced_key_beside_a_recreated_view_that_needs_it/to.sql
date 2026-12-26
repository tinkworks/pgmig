-- a_view needs the new key (GROUP BY), and b_view needs a_view: both go and come back with the keys.
-- Two tables in the view: every server version then prints the columns with their table.
CREATE TABLE t (id int, k int NOT NULL, v bigint, PRIMARY KEY (id, k));
CREATE TABLE one (n int);
CREATE VIEW a_view AS SELECT t.v FROM t, one GROUP BY t.id, t.k;
CREATE VIEW b_view AS SELECT a_view.v FROM a_view, one;
