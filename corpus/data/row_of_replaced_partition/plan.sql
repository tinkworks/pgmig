DROP TABLE public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (0) TO (200);
INSERT INTO public.t (id, k) VALUES
    ('1', '10');
