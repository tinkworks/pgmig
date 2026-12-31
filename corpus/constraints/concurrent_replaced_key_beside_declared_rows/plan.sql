-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY b_pkey_pgmig_new ON public.b USING btree (id, k);
ALTER TABLE public.a DROP CONSTRAINT a_pkey;
ALTER TABLE public.b DROP CONSTRAINT b_pkey;
INSERT INTO public.a (id, k) VALUES
    ('1', 'y');
ALTER TABLE public.a ADD CONSTRAINT a_pkey PRIMARY KEY (id, k);
ALTER TABLE public.b ADD CONSTRAINT b_pkey PRIMARY KEY USING INDEX b_pkey_pgmig_new;
