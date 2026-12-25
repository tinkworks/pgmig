DROP VIEW public.v;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT x + 1::bigint$function$;
CREATE VIEW public.v AS SELECT public.f(1) > 1 AS more;
