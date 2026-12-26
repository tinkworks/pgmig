-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_pkey_pgmig_new ON public.t USING btree (id, k);
ALTER TABLE public.t DROP CONSTRAINT t_pkey;
ALTER TABLE public.t ADD CONSTRAINT t_pkey PRIMARY KEY USING INDEX t_pkey_pgmig_new;
DROP VIEW public.b_view;
DROP VIEW public.a_view;
ALTER TABLE public.t ALTER COLUMN v TYPE bigint;
CREATE VIEW public.a_view AS SELECT t.v
   FROM public.t,
    public.one
  GROUP BY t.id, t.k;
CREATE VIEW public.b_view AS SELECT a_view.v
   FROM public.a_view,
    public.one;
