-- The view needs the primary key (GROUP BY), so it is created after the swap.
CREATE TABLE t (id int, k text NOT NULL, v int, PRIMARY KEY (id, k));
CREATE TABLE one (n int);
-- Two tables: every server version then prints the columns with their table.
CREATE VIEW a_view AS SELECT t.id, t.k, t.v FROM t, one GROUP BY t.id, t.k;
