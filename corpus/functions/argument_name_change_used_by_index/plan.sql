DROP INDEX public.t_f;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(y integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT y + 2$function$;
CREATE INDEX t_f ON public.t USING btree (public.f(n));
