CREATE TABLE public.s_2 PARTITION OF public.s FOR VALUES FROM (50) TO (100);
INSERT INTO public.t (id, k, v) VALUES
    ('1', '60', 'a'),
    ('2', '10', 'b');
ALTER TABLE public.t ALTER COLUMN v SET NOT NULL;
ALTER TABLE public.s DETACH PARTITION public.s_1;
ALTER TABLE public.s ATTACH PARTITION public.s_1 FOR VALUES FROM (0) TO (40);
