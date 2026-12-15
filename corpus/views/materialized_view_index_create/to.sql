CREATE TABLE public.t (id int);
CREATE MATERIALIZED VIEW public.mv AS SELECT 1 AS id WITH DATA;
CREATE UNIQUE INDEX mv_id_idx ON public.mv (id);
