INSERT INTO public.t VALUES (3000000000, 'c');
REFRESH MATERIALIZED VIEW public.stored;
SELECT 1 / (count(*) = 2)::int FROM public.stored;
