-- The view needs the primary key (GROUP BY), so it is created after the swap.
CREATE TABLE t (id int, k text NOT NULL, v int, PRIMARY KEY (id, k));
CREATE VIEW a_view AS SELECT id, k, v FROM t GROUP BY id, k;
