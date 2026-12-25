DROP INDEX public.stored_name;
DROP VIEW public.shows_it;
DROP MATERIALIZED VIEW public.stored;
DROP VIEW public.over_it;
DROP VIEW public.reads_it;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
CREATE VIEW public.reads_it WITH (security_barrier=true) AS SELECT t.name
   FROM public.t,
    public.one
  WHERE t.id > one.k;
CREATE VIEW public.over_it AS SELECT reads_it.name
   FROM public.reads_it,
    public.one;
CREATE VIEW public.shows_it AS SELECT t.id,
    t.name
   FROM public.t,
    public.one;
CREATE MATERIALIZED VIEW public.stored AS SELECT over_it.name
   FROM public.over_it,
    public.one WITH DATA;
CREATE INDEX stored_name ON public.stored USING btree (name);
COMMENT ON VIEW public.reads_it IS 'kept';
