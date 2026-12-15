CREATE TABLE public.t (id int);
CREATE MATERIALIZED VIEW public.mv WITH (fillfactor = 70) AS SELECT 1 AS id WITH DATA;
