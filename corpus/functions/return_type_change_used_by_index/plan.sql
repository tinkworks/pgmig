DROP INDEX public.t_f;
DROP INDEX public.t_id;
DROP INDEX public.m_f;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
CREATE INDEX t_f ON public.t USING btree (public.f(n));
CREATE UNIQUE INDEX t_id ON public.t USING btree (id) WHERE (public.f(n) > 0);
CREATE INDEX m_f ON public.m USING btree (public.f(n));
COMMENT ON INDEX public.t_f IS 'by f';
