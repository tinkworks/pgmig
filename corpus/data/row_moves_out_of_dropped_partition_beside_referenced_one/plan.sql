DELETE FROM public.t WHERE id = '4';
UPDATE public.t SET k = '120' WHERE id = '1';
DROP TABLE public.t_1;
INSERT INTO public.t (id, k) VALUES
    ('3', '130');
UPDATE public.o SET t_id = '1', t_k = '120' WHERE id = '1';
