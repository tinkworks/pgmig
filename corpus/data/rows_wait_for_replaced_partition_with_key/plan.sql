ALTER TABLE public.t DETACH PARTITION public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (0) TO (100);
DROP TABLE public.t_1;
DELETE FROM public.x WHERE id = '1';
INSERT INTO public.x (id) VALUES
    ('5');
INSERT INTO public.t (id) VALUES
    ('2');
UPDATE public.o SET t_id = '2' WHERE id = '1';
