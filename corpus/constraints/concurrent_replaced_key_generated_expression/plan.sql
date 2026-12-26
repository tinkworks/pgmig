-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_key_pgmig_new ON public.t USING btree (id);
ALTER TABLE public.t DROP CONSTRAINT t_key;
ALTER TABLE public.u DROP CONSTRAINT u_key;
ALTER TABLE public.t ALTER COLUMN g SET EXPRESSION AS (b);
ALTER TABLE public.u ALTER COLUMN g SET EXPRESSION AS (b);
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE USING INDEX t_key_pgmig_new;
ALTER TABLE public.u ADD CONSTRAINT u_key UNIQUE (g, id);
