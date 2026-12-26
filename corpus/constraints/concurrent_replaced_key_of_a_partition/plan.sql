-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p1_key_pgmig_new ON public.p1 USING btree (id);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p21_key_pgmig_new ON public.p21 USING btree (id);
ALTER TABLE public.p1 DROP CONSTRAINT p1_key;
ALTER TABLE public.p21 DROP CONSTRAINT p21_key;
ALTER TABLE public.p ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.p1 ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.p2 ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.p21 ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.p1 ADD CONSTRAINT p1_key UNIQUE USING INDEX p1_key_pgmig_new;
ALTER TABLE public.p21 ADD CONSTRAINT p21_key UNIQUE USING INDEX p21_key_pgmig_new;
