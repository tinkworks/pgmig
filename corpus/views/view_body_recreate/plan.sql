DROP VIEW public.v;
CREATE VIEW public.v AS SELECT id,
    id::text AS label
   FROM public.t;
