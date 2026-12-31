-- pgmig:data insert public.t
CREATE TABLE t (id int PRIMARY KEY, note text) PARTITION BY RANGE (id);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
INSERT INTO t VALUES (1, 'new'), (2, 'same'), (3, 'more'), (500, 'other');
