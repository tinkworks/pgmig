CREATE FUNCTION public.old_rate(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 2';
CREATE TABLE public.t (a int, b int GENERATED ALWAYS AS (public.old_rate(a)) STORED);
