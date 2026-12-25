CREATE TABLE t (code text PRIMARY KEY, label text, old text);
CREATE TABLE one (n integer);
CREATE VIEW labels AS SELECT label FROM t;
INSERT INTO t VALUES ('a', 'before', 'x');
INSERT INTO one VALUES (1);
