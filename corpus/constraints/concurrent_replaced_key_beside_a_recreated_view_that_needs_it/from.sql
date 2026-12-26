CREATE TABLE t (id int PRIMARY KEY, k int NOT NULL, v int);
CREATE TABLE one (n int);
CREATE VIEW a_view AS SELECT t.v FROM t, one;
CREATE VIEW b_view AS SELECT a_view.v FROM a_view, one;
