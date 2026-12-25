CREATE DOMAIN public.amount AS int;
CREATE FUNCTION public.f(x public.amount) RETURNS boolean LANGUAGE sql AS 'SELECT x > 1';
CREATE VIEW public.v AS SELECT public.f(1::public.amount) AS more;
