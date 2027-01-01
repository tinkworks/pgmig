INSERT INTO public.t (id) VALUES
    ('500');
UPDATE public.o SET m_id = '500' WHERE id = '1';
DELETE FROM public.t WHERE id = '5';
ALTER TABLE public.m DETACH PARTITION public.m_1;
DROP TABLE public.m_1;
