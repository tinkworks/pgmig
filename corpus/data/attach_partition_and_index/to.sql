-- pgmig:data upsert public.codes key (id)
CREATE TABLE codes (id integer NOT NULL, label text) PARTITION BY RANGE (id);
CREATE TABLE codes_low PARTITION OF codes FOR VALUES FROM (0) TO (10);
CREATE TABLE codes_high PARTITION OF codes FOR VALUES FROM (10) TO (20);
CREATE INDEX codes_label ON codes (label);
INSERT INTO codes VALUES (1, 'one'), (2, 'two');
