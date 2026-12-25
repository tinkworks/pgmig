DROP MATERIALIZED VIEW public.stored;
DROP VIEW public.reader;
DROP VIEW public.base;
CREATE VIEW public.base AS SELECT t.id
   FROM public.t,
    public.one;
CREATE VIEW public.reader AS SELECT base.id
   FROM public.base,
    public.one;
CREATE MATERIALIZED VIEW public.stored AS SELECT reader.id
   FROM public.reader,
    public.one WITH DATA;
