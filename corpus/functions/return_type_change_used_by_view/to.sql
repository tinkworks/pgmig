CREATE FUNCTION public.f(x int) RETURNS bigint LANGUAGE sql AS 'SELECT x + 1::bigint';
CREATE VIEW public.v AS SELECT public.f(1) > 1 AS more;
