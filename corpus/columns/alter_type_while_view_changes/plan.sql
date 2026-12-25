DROP VIEW public.moves;
DROP VIEW public.v;
DROP VIEW public.gone;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
CREATE VIEW public.moves AS SELECT 1 AS n
   FROM public.t,
    public.one
  WHERE t.id > one.k;
CREATE VIEW public.v AS SELECT t.name
   FROM public.t,
    public.one
  WHERE t.id > 2;
