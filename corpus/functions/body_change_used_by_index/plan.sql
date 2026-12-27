DROP INDEX public.t_f;
DROP INDEX public.t_n;
DROP INDEX public.m_f;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
CREATE INDEX t_f ON public.t USING btree (public.f(n));
CREATE UNIQUE INDEX t_n ON public.t USING btree (n) WHERE (public.f(n) > 11);
CREATE INDEX m_f ON public.m USING btree (public.f(n));
COMMENT ON INDEX public.t_f IS 'by f';
