ALTER TABLE public.t DETACH PARTITION public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (50) TO (100);
ALTER TABLE public.t ATTACH PARTITION public.t_1 FOR VALUES FROM (0) TO (50);
CREATE MATERIALIZED VIEW public.m AS SELECT ( SELECT count(*) AS count
           FROM public.t) AS all_rows,
    ( SELECT count(*) AS count
           FROM public.t_2) AS new_rows WITH DATA;
