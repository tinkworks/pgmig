DROP VIEW public.v;
ALTER TABLE public.t ALTER COLUMN y TYPE bigint;
CREATE VIEW public.v AS SELECT t.id,
    t.y
   FROM public.t,
    public.one;
COMMENT ON VIEW public.v IS 'ids';
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_key_pgmig_new ON public.t USING btree (y);
ALTER TABLE public.t DROP CONSTRAINT t_key;
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE USING INDEX t_key_pgmig_new;
