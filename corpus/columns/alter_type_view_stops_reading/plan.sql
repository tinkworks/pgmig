CREATE OR REPLACE VIEW public.v AS SELECT t.n
   FROM public.t,
    public.u
  WHERE t.n > u.m;
ALTER TABLE public.t ALTER COLUMN id TYPE bigint;
