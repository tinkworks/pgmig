ALTER TABLE public.t DROP COLUMN old;
UPDATE public.t SET label = 'after' WHERE code = 'a';
CREATE MATERIALIZED VIEW public.stored AS SELECT label
   FROM public.labels WITH DATA;
