-- The key is int, not bigint: pgmem prints the bounds of a bigint key without the quotes Postgres gives
-- them (tinkworks/pgmem#869).
CREATE TABLE t (id int) PARTITION BY LIST (id);
CREATE TABLE t_1 PARTITION OF t FOR VALUES IN (40, 41);
