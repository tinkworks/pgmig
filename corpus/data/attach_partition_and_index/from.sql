CREATE TABLE codes (id integer NOT NULL, label text) PARTITION BY RANGE (id);
CREATE TABLE codes_low PARTITION OF codes FOR VALUES FROM (0) TO (10);
CREATE TABLE codes_high (id integer NOT NULL, label text);
INSERT INTO codes VALUES (1, 'old');
