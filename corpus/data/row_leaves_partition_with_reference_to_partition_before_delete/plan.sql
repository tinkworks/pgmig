INSERT INTO public.t (id, k) VALUES
    ('3', '2');
UPDATE public.o SET region = '2' WHERE id = '1';
DELETE FROM public.t WHERE id = '1';
