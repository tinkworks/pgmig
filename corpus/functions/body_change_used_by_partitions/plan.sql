DROP INDEX public.p_f;
DROP INDEX public.p2_own;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.p SET n = n;
CREATE INDEX p_f ON public.p USING btree (public.f(n));
CREATE INDEX p2_own ON public.p2 USING btree (public.f(id));
