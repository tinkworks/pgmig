CREATE TABLE t (code text PRIMARY KEY, label text, old text);
CREATE VIEW labels AS SELECT label FROM t;
INSERT INTO t VALUES ('a', 'before', 'x');
