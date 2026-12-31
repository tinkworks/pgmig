UPDATE public.t SET k = '230' WHERE id = '3';
DROP TABLE public.t_1;
INSERT INTO public.t (id, k, label) VALUES
    ('1', '10', 'a'),
    ('2', '20', 'changed');
