CREATE FUNCTION public.first_id()
 RETURNS integer
 LANGUAGE sql
AS $function$SELECT min(id) FROM public.items$function$;
CREATE OR REPLACE FUNCTION public.total()
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT count(*) FROM public.items$function$;
