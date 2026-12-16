CREATE FUNCTION public.add(a integer, b integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE STRICT
AS $function$SELECT a + b$function$;
CREATE PROCEDURE public.noop(a integer)
 LANGUAGE sql
AS $procedure$SELECT 1$procedure$;
COMMENT ON FUNCTION public.add(integer, integer) IS 'sum';
COMMENT ON PROCEDURE public.noop(integer) IS 'does nothing';
