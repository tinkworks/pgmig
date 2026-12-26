DROP INDEX public.m_id;
DROP MATERIALIZED VIEW public.m;
ALTER TABLE public.t ALTER COLUMN y TYPE bigint;
CREATE MATERIALIZED VIEW public.m AS SELECT t.id,
    t.y
   FROM public.t,
    public.one WITH DATA;
CREATE UNIQUE INDEX m_id ON public.m USING btree (id);
-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_key_pgmig_new ON public.t USING btree (y);
ALTER TABLE public.t DROP CONSTRAINT t_key;
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE USING INDEX t_key_pgmig_new;
