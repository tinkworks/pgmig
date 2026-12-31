-- Only the new values of g are unique, so the index is built after the expression, which needs f.
CREATE FUNCTION public.f(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'select $1';
CREATE TABLE t (id int NOT NULL, a int, g int GENERATED ALWAYS AS (public.f(a)) STORED, CONSTRAINT t_key UNIQUE (g));
