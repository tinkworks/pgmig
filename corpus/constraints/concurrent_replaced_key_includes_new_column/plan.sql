CREATE FUNCTION public.f()
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$select 1$function$;
ALTER TABLE public.p ADD COLUMN n integer DEFAULT public.f();
ALTER TABLE public.t ADD COLUMN "n N" integer DEFAULT public.f();
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p1_key_pgmig_new ON public.p1 USING btree (id) INCLUDE (n);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_key_pgmig_new ON public.t USING btree (id) INCLUDE ("n N");
ALTER TABLE public.p1 DROP CONSTRAINT p1_key;
ALTER TABLE public.t DROP CONSTRAINT t_key;
ALTER TABLE public.p1 ADD CONSTRAINT p1_key UNIQUE USING INDEX p1_key_pgmig_new;
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE USING INDEX t_key_pgmig_new;
