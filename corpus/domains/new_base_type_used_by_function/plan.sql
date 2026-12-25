DROP VIEW public.v;
DROP FUNCTION public.f(public.amount);
DROP DOMAIN public.amount;
CREATE DOMAIN public.amount AS bigint;
CREATE FUNCTION public.f(x public.amount)
 RETURNS boolean
 LANGUAGE sql
AS $function$SELECT x > 1$function$;
CREATE VIEW public.v AS SELECT public.f(1::public.amount) AS more;
