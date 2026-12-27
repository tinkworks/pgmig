DROP INDEX public.t_f;
CREATE OR REPLACE FUNCTION public.inner_f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
CREATE INDEX t_f ON public.t USING btree (public.outer_f(n));
