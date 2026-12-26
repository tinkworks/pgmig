ALTER TABLE public.u ALTER COLUMN id SET NOT NULL;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY k_id_key_pgmig_new ON public.k USING btree (id);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY u_pkey_pgmig_new ON public.u USING btree (id);
ALTER TABLE public.k DROP CONSTRAINT k_pkey;
ALTER TABLE public.u DROP CONSTRAINT u_id_key;
ALTER TABLE public.k ALTER COLUMN id DROP NOT NULL;
ALTER TABLE public.k ADD CONSTRAINT k_id_key UNIQUE USING INDEX k_id_key_pgmig_new;
ALTER TABLE public.u ADD CONSTRAINT u_pkey PRIMARY KEY USING INDEX u_pkey_pgmig_new;
ALTER TABLE public.k DROP COLUMN old;
