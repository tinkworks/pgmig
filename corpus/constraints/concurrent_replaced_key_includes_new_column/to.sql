-- The indexes are built after the columns they include (of p, for p1), which need f.
CREATE FUNCTION public.f() RETURNS int LANGUAGE sql IMMUTABLE AS 'select 1';
CREATE TABLE t (id int NOT NULL, k int NOT NULL, "n N" int DEFAULT public.f(), CONSTRAINT t_key UNIQUE (id) INCLUDE ("n N"));
CREATE TABLE p (id int NOT NULL, k int NOT NULL, n int DEFAULT public.f()) PARTITION BY RANGE (k);
CREATE TABLE p1 PARTITION OF p (CONSTRAINT p1_key UNIQUE (id) INCLUDE (n)) FOR VALUES FROM (0) TO (10);
