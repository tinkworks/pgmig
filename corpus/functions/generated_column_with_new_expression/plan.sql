CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
ALTER TABLE public.t ALTER COLUMN g SET EXPRESSION AS ((public.f(n) + 1));
