ALTER TABLE public.t DETACH PARTITION public.t_1;
INSERT INTO public.t (id) VALUES
    ('3');
INSERT INTO public.o (id, t_id) VALUES
    ('1', '3');
DROP TABLE public.t_1;
