DROP VIEW public.moves;
DROP VIEW public.v;
DROP VIEW public.gone;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
CREATE VIEW public.moves AS SELECT 1 AS n
   FROM public.t
  WHERE id > 3;
CREATE VIEW public.v AS SELECT name
   FROM public.t
  WHERE id > 2;
