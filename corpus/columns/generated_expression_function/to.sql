CREATE FUNCTION public.new_rate(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 3';
CREATE TABLE public.t (a int, b int GENERATED ALWAYS AS (public.new_rate(a)) STORED);
