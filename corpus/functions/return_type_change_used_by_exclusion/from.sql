CREATE FUNCTION public.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.t (n int, CONSTRAINT t_excl EXCLUDE USING btree (public.f(n) WITH =));
