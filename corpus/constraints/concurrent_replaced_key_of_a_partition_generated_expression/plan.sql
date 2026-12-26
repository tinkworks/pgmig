-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p1_key_pgmig_new ON public.p1 USING btree (id);
ALTER TABLE public.p1 DROP CONSTRAINT p1_key;
ALTER TABLE public.p2 DROP CONSTRAINT p2_key;
ALTER TABLE public.p ALTER COLUMN g SET EXPRESSION AS (b);
ALTER TABLE public.p1 ADD CONSTRAINT p1_key UNIQUE USING INDEX p1_key_pgmig_new;
ALTER TABLE public.p2 ADD CONSTRAINT p2_key UNIQUE (g);
