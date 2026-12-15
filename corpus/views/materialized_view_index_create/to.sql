CREATE TABLE public.t (id int);
CREATE MATERIALIZED VIEW public.mv AS SELECT id FROM public.t WITH DATA;
CREATE UNIQUE INDEX public.mv_id_idx ON public.mv (id);
