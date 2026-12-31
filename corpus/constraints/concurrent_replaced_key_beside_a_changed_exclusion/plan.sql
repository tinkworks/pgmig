ALTER TABLE public.b DROP CONSTRAINT b_excl;
ALTER TABLE public.b ADD CONSTRAINT b_excl EXCLUDE USING btree (y WITH =, x WITH =);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY a_key_pgmig_new ON public.a USING btree (y);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY c_key_pgmig_new ON public.c USING btree (x);
ALTER TABLE public.a DROP CONSTRAINT a_key;
ALTER TABLE public.c DROP CONSTRAINT c_key;
ALTER TABLE public.c DROP CONSTRAINT c_excl;
ALTER TABLE public.a ADD CONSTRAINT a_key UNIQUE USING INDEX a_key_pgmig_new;
ALTER TABLE public.c ADD CONSTRAINT c_key UNIQUE USING INDEX c_key_pgmig_new;
