ALTER TABLE public.n ADD COLUMN added integer DEFAULT 0 NOT NULL;
ALTER TABLE public.n ALTER COLUMN k SET NOT NULL;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY n_pkey_pgmig_new ON public.n USING btree (id, k, added);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_pkey_pgmig_new ON public.t USING btree (id, k);
ALTER TABLE public.n DROP CONSTRAINT n_pkey;
ALTER TABLE public.t DROP CONSTRAINT t_pkey;
ALTER TABLE public.n ADD CONSTRAINT n_pkey PRIMARY KEY USING INDEX n_pkey_pgmig_new;
ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY USING INDEX t_pkey_pgmig_new;
