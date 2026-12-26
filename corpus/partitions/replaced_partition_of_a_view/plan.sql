ALTER TABLE public.t DETACH PARTITION public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (0) TO (100);
CREATE OR REPLACE VIEW public.v AS SELECT count(*) AS n
   FROM public.t_2;
DROP TABLE public.t_1;
