CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE COST 5
AS $function$SELECT x + 1$function$;
