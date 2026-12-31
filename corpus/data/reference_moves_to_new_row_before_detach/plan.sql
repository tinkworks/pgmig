INSERT INTO public.t (id) VALUES
    ('500');
UPDATE public.o SET t_id = '500' WHERE id = '1';
ALTER TABLE public.t DETACH PARTITION public.t_1;
DROP TABLE public.t_1;
