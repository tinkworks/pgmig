CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (100) TO (200);
INSERT INTO public.t (id) VALUES
    ('101');
UPDATE public.o SET t_id = '101' WHERE id = '1';
ALTER TABLE public.t DETACH PARTITION public.t_1;
DROP TABLE public.t_1;
