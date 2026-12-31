DROP TABLE public.s_1;
CREATE TABLE public.s_2 PARTITION OF public.s FOR VALUES FROM (50) TO (100);
INSERT INTO public.t (id, k) VALUES
    ('1', '60');
