ALTER TABLE public.t DETACH PARTITION public.t_1;
DROP TABLE public.t_1;
DELETE FROM public.x WHERE id = '1';
INSERT INTO public.x (id) VALUES
    ('5');
UPDATE public.t SET note = 'c' WHERE id = '101';
