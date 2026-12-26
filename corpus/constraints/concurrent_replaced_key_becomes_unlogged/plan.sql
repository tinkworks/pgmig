-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY p_pkey_pgmig_new ON public.p USING btree (id, k);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY q_pkey_pgmig_new ON public.q USING btree (id, k);
ALTER TABLE public.c DROP CONSTRAINT c_fk;
ALTER TABLE public.d DROP CONSTRAINT d_fk;
ALTER TABLE public.p DROP CONSTRAINT p_pkey;
ALTER TABLE public.q DROP CONSTRAINT q_pkey;
ALTER TABLE public.d SET LOGGED;
ALTER TABLE public.p SET UNLOGGED;
ALTER TABLE public.p ADD CONSTRAINT p_pkey PRIMARY KEY USING INDEX p_pkey_pgmig_new;
ALTER TABLE public.q ADD CONSTRAINT q_pkey PRIMARY KEY USING INDEX q_pkey_pgmig_new;
