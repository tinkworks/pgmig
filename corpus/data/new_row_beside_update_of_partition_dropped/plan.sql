UPDATE public.t SET note = 'changed' WHERE id = '500';
DROP TABLE public.t_1;
INSERT INTO public.t (id, note) VALUES
    ('3', 'new');
