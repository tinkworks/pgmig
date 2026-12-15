CREATE OR REPLACE FUNCTION public.f()
 RETURNS integer
 LANGUAGE sql
 SET search_path TO 'public', 'pg_catalog'
 SET work_mem TO '64MB'
AS $function$SELECT 1$function$;
