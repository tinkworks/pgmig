CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a + 1';
CREATE FUNCTION public.f(a bigint) RETURNS bigint LANGUAGE sql AS 'SELECT a + 1';
