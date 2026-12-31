ALTER TABLE public.t DETACH PARTITION public.t_1;
CREATE TABLE public.t_3 PARTITION OF public.t FOR VALUES FROM (0) TO (200);
INSERT INTO public.t (id, label) VALUES
    ('1', 'a'),
    ('202', 'new');
UPDATE public.o SET t_id = '202' WHERE id = '1';
INSERT INTO public.o (id, t_id) VALUES
    ('2', '1');
DROP TABLE public.t_1;
