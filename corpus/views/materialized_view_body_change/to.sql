CREATE TABLE public.t (id int);
CREATE MATERIALIZED VIEW public.mv AS SELECT id + 1 AS id FROM public.t WITH DATA;
CREATE INDEX public.mv_id_idx ON public.mv (id);
