ALTER TABLE public.t DROP CONSTRAINT t_range;
ALTER TABLE public.t DROP CONSTRAINT t_where;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
SET CONSTRAINTS ALL IMMEDIATE;
UPDATE public.t SET n = n;
ALTER TABLE public.t ADD CONSTRAINT t_range EXCLUDE USING gist (int4range(g, (g + 1)) WITH &&);
ALTER TABLE public.t ADD CONSTRAINT t_where EXCLUDE USING btree (n WITH =) WHERE ((g > 0));
