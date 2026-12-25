CREATE FUNCTION public.f(x int) RETURNS int LANGUAGE sql AS 'SELECT x + 1';
CREATE VIEW public.v AS SELECT public.f(1) > 1 AS more;
