CREATE FUNCTION public.fn(x integer)
 RETURNS integer
 LANGUAGE sql
AS $function$SELECT x + 1$function$;
CREATE VIEW public.v AS SELECT public.fn(1) AS id;
