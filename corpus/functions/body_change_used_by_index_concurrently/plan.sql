-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
DROP INDEX CONCURRENTLY public.t_f;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
DROP INDEX CONCURRENTLY public.t_n;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
DROP INDEX CONCURRENTLY public.m_f;
CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY t_f ON public.t USING btree (public.f(n));
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_n ON public.t USING btree (n) WHERE (public.f(n) > 11);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY m_f ON public.m USING btree (public.f(n));
COMMENT ON INDEX public.t_f IS 'by f';
