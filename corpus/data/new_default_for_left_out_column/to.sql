-- pgmig:data sync public.t (label)
CREATE FUNCTION new_ref() RETURNS text LANGUAGE sql AS 'SELECT ''made''::text';
CREATE TABLE t (code text PRIMARY KEY, label text, ref text DEFAULT new_ref());
INSERT INTO t (code, label) VALUES ('a', 'A'), ('b', 'B');
