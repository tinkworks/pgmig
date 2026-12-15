CREATE OR REPLACE FUNCTION public.series(n integer)
 RETURNS SETOF integer
 LANGUAGE sql
 COST 50 ROWS 25
AS $function$SELECT n$function$;
