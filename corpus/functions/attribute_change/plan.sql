CREATE OR REPLACE FUNCTION public.compute(a integer, b integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE PARALLEL SAFE STRICT SECURITY DEFINER COST 5
 SET search_path TO 'public'
AS $function$SELECT a + b$function$;
COMMENT ON FUNCTION public.compute(integer, integer) IS 'sum';
