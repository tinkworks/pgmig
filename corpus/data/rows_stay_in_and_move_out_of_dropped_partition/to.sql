-- pgmig:data upsert public.t (k, label) key (id)
CREATE TABLE t (id int NOT NULL, k int NOT NULL, label text, note text) PARTITION BY RANGE (k);
CREATE TABLE t_rest PARTITION OF t DEFAULT;
INSERT INTO t VALUES (1, 10, 'a'), (2, 20, 'changed'), (3, 230, 'c');
