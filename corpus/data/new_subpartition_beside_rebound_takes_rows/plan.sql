ALTER TABLE public.s DETACH PARTITION public.s_1;
CREATE TABLE public.s_2 PARTITION OF public.s FOR VALUES FROM (50) TO (100);
ALTER TABLE public.s ATTACH PARTITION public.s_1 FOR VALUES FROM (0) TO (50);
INSERT INTO public.t (id, k) VALUES
    ('1', '60'),
    ('2', '10');
