CREATE TABLE public.s_2 PARTITION OF public.s FOR VALUES FROM (100) TO (200);
INSERT INTO public.t (id, k) VALUES
    ('1', '101');
UPDATE public.o SET b = '101' WHERE id = '1';
DELETE FROM public.t WHERE id = '1' AND k = '1';
ALTER TABLE public.s DETACH PARTITION public.s_1;
ALTER TABLE public.s ATTACH PARTITION public.s_1 FOR VALUES FROM (0) TO (50);
