DELETE FROM public.t WHERE id = '1';
INSERT INTO public.t (id, k, name) VALUES
    ('3', '2', 'a');
DELETE FROM public.p WHERE id = '1' AND k = '2';
