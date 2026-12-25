ALTER TABLE public.t DROP COLUMN old;
UPDATE public.t SET label = 'after' WHERE code = 'a';
CREATE MATERIALIZED VIEW public.stored AS SELECT labels.label
   FROM public.labels,
    public.one WITH DATA;
