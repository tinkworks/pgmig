-- The type change drops the default of n first. The new one is set before the build, with the function it calls.
CREATE FUNCTION next_n() RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE TABLE t (id int, y int NOT NULL CONSTRAINT t_key UNIQUE, n int NOT NULL DEFAULT public.next_n());
