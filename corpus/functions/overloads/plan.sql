CREATE FUNCTION public.f(a bigint)
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT a + 1$function$;
CREATE OR REPLACE FUNCTION public.f(a integer)
 RETURNS integer
 LANGUAGE sql
AS $function$SELECT a + 1$function$;
DROP FUNCTION public.f(text);
