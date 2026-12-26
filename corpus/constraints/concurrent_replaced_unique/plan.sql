-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY d_new_pgmig_new ON public.d USING btree (a, b);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_a_key_pgmig_new ON public.t USING btree (a) INCLUDE (b) NULLS NOT DISTINCT;
ALTER TABLE public.d DROP CONSTRAINT d_old;
ALTER TABLE public.t DROP CONSTRAINT t_a_key;
ALTER TABLE public.d ADD CONSTRAINT d_new UNIQUE USING INDEX d_new_pgmig_new DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE public.t ADD CONSTRAINT t_a_key UNIQUE USING INDEX t_a_key_pgmig_new;
