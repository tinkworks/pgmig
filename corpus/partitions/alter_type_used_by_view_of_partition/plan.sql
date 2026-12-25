DROP VIEW public.v;
ALTER TABLE public.p ALTER COLUMN v TYPE bigint;
CREATE VIEW public.v AS SELECT id
   FROM public.p1
  WHERE v > 0;
