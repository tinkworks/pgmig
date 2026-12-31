DROP INDEX public.t_same;
ALTER TABLE public.t DROP COLUMN same;
ALTER TABLE public.t DROP COLUMN edited;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS numeric
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.t ADD COLUMN same integer GENERATED ALWAYS AS ((public.f(n) + (1)::numeric)) STORED;
ALTER TABLE public.t ADD COLUMN edited integer GENERATED ALWAYS AS ((public.f(n) * (3)::numeric)) STORED;
CREATE INDEX t_same ON public.t USING btree (same);
