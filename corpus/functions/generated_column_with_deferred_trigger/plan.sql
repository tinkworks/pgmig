DROP INDEX public.t_f;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.t SET n = n;
CREATE INDEX t_f ON public.t USING btree (public.f(n));
