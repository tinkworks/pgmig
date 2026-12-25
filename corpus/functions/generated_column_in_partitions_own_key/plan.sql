DROP INDEX public.p1a_g;
ALTER TABLE public.p2 DROP CONSTRAINT p2_g_key;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.p SET n = n;
CREATE UNIQUE INDEX p1a_g ON public.p1a USING btree (g);
ALTER TABLE public.p2 ADD CONSTRAINT p2_g_key UNIQUE (g);
