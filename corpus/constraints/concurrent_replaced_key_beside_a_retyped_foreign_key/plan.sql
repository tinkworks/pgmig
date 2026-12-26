ALTER TABLE public.t DROP CONSTRAINT t_fk;
ALTER TABLE public.r ALTER COLUMN k TYPE bigint;
ALTER TABLE public.t ALTER COLUMN k TYPE bigint;
ALTER TABLE public.t ADD CONSTRAINT t_fk FOREIGN KEY (k) REFERENCES public.r(k);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_key_pgmig_new ON public.t USING btree (id, k);
ALTER TABLE public.t DROP CONSTRAINT t_key;
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE USING INDEX t_key_pgmig_new;
