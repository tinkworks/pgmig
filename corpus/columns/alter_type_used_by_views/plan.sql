DROP INDEX public.stored_name;
DROP VIEW public.shows_it;
DROP MATERIALIZED VIEW public.stored;
DROP VIEW public.over_it;
DROP VIEW public.reads_it;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
CREATE VIEW public.reads_it WITH (security_barrier=true) AS SELECT name
   FROM public.t
  WHERE id > 1;
CREATE VIEW public.over_it AS SELECT name
   FROM public.reads_it;
CREATE VIEW public.shows_it AS SELECT id,
    name
   FROM public.t;
CREATE MATERIALIZED VIEW public.stored AS SELECT name
   FROM public.over_it WITH DATA;
CREATE INDEX stored_name ON public.stored USING btree (name);
COMMENT ON VIEW public.reads_it IS 'kept';
