-- Runs outside a transaction: Postgres refuses it inside one.
-- pgmig:notx
CREATE UNIQUE INDEX CONCURRENTLY t_key_pgmig_new ON public.t USING btree (y);
DROP INDEX public.m_id;
ALTER TABLE public.t DROP CONSTRAINT t_key;
ALTER TABLE public.t ADD CONSTRAINT t_key UNIQUE USING INDEX t_key_pgmig_new;
DROP MATERIALIZED VIEW public.m;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
CREATE MATERIALIZED VIEW public.m AS SELECT t.id
   FROM public.t,
    public.one WITH DATA;
CREATE UNIQUE INDEX m_id ON public.m USING btree (id);
