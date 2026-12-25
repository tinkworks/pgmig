-- pgmig:data sync public.t (code)
CREATE TABLE t (id integer GENERATED ALWAYS AS IDENTITY, code text PRIMARY KEY);
INSERT INTO t (code) VALUES ('a'), ('b');
