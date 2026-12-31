-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p1_key_pgmig_new ON public.p1 USING btree (k);
ALTER TABLE public.p1 REPLICA IDENTITY DEFAULT;
ALTER TABLE public.p1 DROP CONSTRAINT p1_key;
ALTER TABLE public.p ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.p1 ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.p1 ADD CONSTRAINT p1_key UNIQUE USING INDEX p1_key_pgmig_new;
