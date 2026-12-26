-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY r_key_pgmig_new ON public.r USING btree (j);
ALTER TABLE public.p1 DROP CONSTRAINT p1_fk;
ALTER TABLE public.r DROP CONSTRAINT r_key;
ALTER TABLE public.p ALTER COLUMN k TYPE text;
ALTER TABLE public.r ADD CONSTRAINT r_key UNIQUE USING INDEX r_key_pgmig_new;
