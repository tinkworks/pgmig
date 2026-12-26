-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY s_b_pgmig_new ON public.s USING btree (b);
ALTER TABLE public.s ADD CONSTRAINT s_b UNIQUE USING INDEX s_b_pgmig_new;
ALTER TABLE public.s REPLICA IDENTITY USING INDEX s_b;
ALTER TABLE public.s DROP CONSTRAINT s_a;
