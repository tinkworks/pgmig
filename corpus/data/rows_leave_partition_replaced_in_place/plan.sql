UPDATE public.o SET t_id = '101' WHERE id = '1';
ALTER TABLE public.t DETACH PARTITION public.t_1;
CREATE TABLE public.t_3 PARTITION OF public.t FOR VALUES FROM (0) TO (100);
DROP TABLE public.t_1;
