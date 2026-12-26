-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY r_key_pgmig_new ON public.r USING btree (b);
ALTER TABLE public.r DROP CONSTRAINT r_key;
ALTER TABLE public.t DROP CONSTRAINT t_fk;
ALTER TABLE public.r ADD CONSTRAINT r_key UNIQUE USING INDEX r_key_pgmig_new;
ALTER TABLE public.t ADD CONSTRAINT t_fk FOREIGN KEY (x) REFERENCES public.r(b);
