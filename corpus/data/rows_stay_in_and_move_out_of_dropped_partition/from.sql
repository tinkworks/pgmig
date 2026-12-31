CREATE TABLE t (id int NOT NULL, k int NOT NULL, label text, note text) PARTITION BY RANGE (k);
CREATE TABLE t_1 PARTITION OF t FOR VALUES FROM (0) TO (100);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
INSERT INTO t VALUES (1, 10, 'a', 'lost'), (2, 20, 'b', 'lost'), (3, 30, 'c', 'kept');
