CREATE OR REPLACE VIEW public.v AS SELECT n
   FROM public.t
  WHERE n > 0;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
