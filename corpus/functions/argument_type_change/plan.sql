CREATE FUNCTION public.f(a bigint)
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT a$function$;
DROP FUNCTION public.f(integer);
