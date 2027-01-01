DELETE FROM public.t WHERE id = '1';
INSERT INTO public.t (id, k, name) VALUES
    ('3', '2', 'a');
UPDATE public.o SET note = 'y' WHERE id = '1';
