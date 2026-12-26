CREATE FUNCTION public.new_rate(integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT $1 * 3$function$;
ALTER TABLE public.t ALTER COLUMN b SET EXPRESSION AS (public.new_rate(a));
DROP FUNCTION public.old_rate(integer);
