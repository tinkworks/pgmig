ALTER TABLE public.t ADD COLUMN v integer;
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_pkey_pgmig_new ON public.t USING btree (id, k);
ALTER TABLE public.t DROP CONSTRAINT t_pkey;
ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY USING INDEX t_pkey_pgmig_new;
CREATE VIEW public.a_view AS SELECT t.id,
    t.k,
    t.v
   FROM public.t,
    public.one
  GROUP BY t.id, t.k;
