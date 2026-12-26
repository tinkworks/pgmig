-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY b_pkey_pgmig_new ON public.b USING btree (id, k);
ALTER TABLE public.a DROP CONSTRAINT a_pkey;
ALTER TABLE public.b DROP CONSTRAINT b_pkey;
ALTER TABLE public.c DROP CONSTRAINT c_u_fkey;
ALTER TABLE public.a DROP CONSTRAINT a_u_key;
ALTER TABLE public.a ALTER COLUMN id TYPE bigint;
ALTER TABLE public.a ADD CONSTRAINT a_pkey PRIMARY KEY (id, k);
ALTER TABLE public.a ADD CONSTRAINT a_u_key UNIQUE (u) DEFERRABLE;
ALTER TABLE public.a ADD CONSTRAINT a_u_k_key UNIQUE (u, k);
ALTER TABLE public.a ADD CONSTRAINT a_u_only UNIQUE (u);
ALTER TABLE public.b ADD CONSTRAINT b_pkey PRIMARY KEY USING INDEX b_pkey_pgmig_new;
ALTER TABLE public.c ADD CONSTRAINT c_u_fkey FOREIGN KEY (u) REFERENCES public.a(u);
