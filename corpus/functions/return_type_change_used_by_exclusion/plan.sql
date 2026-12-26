ALTER TABLE public.t DROP CONSTRAINT t_excl;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.t ADD CONSTRAINT t_excl EXCLUDE USING btree (public.f(n) WITH =);
