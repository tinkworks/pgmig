DROP VIEW public.v;
ALTER TABLE public.p ALTER COLUMN v TYPE bigint;
CREATE VIEW public.v AS SELECT p1.id
   FROM public.p1,
    public.one
  WHERE p1.v > one.k;
