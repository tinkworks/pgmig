CREATE TABLE public.t (
    id integer
);
CREATE MATERIALIZED VIEW public.mv AS SELECT 1 AS id WITH NO DATA;
