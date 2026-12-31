-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
DROP INDEX CONCURRENTLY public.p_old_idx;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p_pkey_pgmig_new ON public.p USING btree (id, code);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p_id_key_pgmig_new ON public.p USING btree (id);
ALTER TABLE public.c DROP CONSTRAINT c_p_id_fkey;
ALTER TABLE public.p DROP CONSTRAINT p_pkey;
ALTER TABLE public.p ADD CONSTRAINT p_pkey PRIMARY KEY USING INDEX p_pkey_pgmig_new;
ALTER TABLE public.p ADD CONSTRAINT p_id_key UNIQUE USING INDEX p_id_key_pgmig_new;
ALTER TABLE public.c ADD CONSTRAINT c_p_id_fkey FOREIGN KEY (p_id) REFERENCES public.p(id);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY a_idx ON public.c USING btree (p_id);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE INDEX CONCURRENTLY p_new_idx ON public.p USING btree (a, id);
