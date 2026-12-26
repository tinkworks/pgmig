-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY b_pkey_pgmig_new ON public.b USING btree (id, k);
ALTER TABLE public.b DROP CONSTRAINT b_pkey;
ALTER TABLE public.c DROP CONSTRAINT c_fk;
ALTER TABLE public.p DROP CONSTRAINT p_key;
ALTER TABLE public.p1 SET UNLOGGED;
ALTER TABLE public.b ADD CONSTRAINT b_pkey PRIMARY KEY USING INDEX b_pkey_pgmig_new;
ALTER TABLE public.p ADD CONSTRAINT p_key PRIMARY KEY (id, k);
