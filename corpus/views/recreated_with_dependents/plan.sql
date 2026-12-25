DROP MATERIALIZED VIEW public.stored;
DROP VIEW public.reader;
DROP VIEW public.base;
CREATE VIEW public.base AS SELECT id
   FROM public.t;
CREATE VIEW public.reader AS SELECT id
   FROM public.base;
CREATE MATERIALIZED VIEW public.stored AS SELECT id
   FROM public.reader WITH DATA;
