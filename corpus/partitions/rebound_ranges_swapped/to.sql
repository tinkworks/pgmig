CREATE TABLE t (id int) PARTITION BY RANGE (id);
-- Each takes the other's range: both leave before either is attached again.
CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (100) TO (200);
CREATE TABLE t_2 PARTITION OF t FOR VALUES FROM (0) TO (100);
