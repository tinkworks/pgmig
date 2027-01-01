CREATE TABLE t (id int, k int, name text, PRIMARY KEY (id, k), UNIQUE (name, k)) PARTITION BY LIST (k);
CREATE TABLE t_2 PARTITION OF t FOR VALUES IN (2);
CREATE TABLE p (k int PRIMARY KEY);
CREATE TABLE o (
    id int PRIMARY KEY,
    t_id int,
    k int REFERENCES p (k) ON DELETE SET NULL,
    FOREIGN KEY (t_id, k) REFERENCES t_2 (id, k)
);
INSERT INTO t VALUES (1, 2, 'a'), (2, 2, 'b');
INSERT INTO p VALUES (2), (3);
INSERT INTO o VALUES (1, 2, 2);
