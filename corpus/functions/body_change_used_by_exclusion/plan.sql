ALTER TABLE public.t DROP CONSTRAINT t_excl;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
ALTER TABLE public.t ADD CONSTRAINT t_excl EXCLUDE USING btree (public.f(n) WITH =) WHERE ((n > 0));
