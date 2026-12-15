CREATE TABLE public.t (id int);
CREATE MATERIALIZED VIEW public.mv AS SELECT id, id AS copy FROM public.t WITH DATA;
CREATE INDEX mv_id_idx ON public.mv (id);
