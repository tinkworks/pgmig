CREATE OR REPLACE VIEW public.v AS SELECT id,
    name,
    id + 1 AS extra
   FROM public.t;
