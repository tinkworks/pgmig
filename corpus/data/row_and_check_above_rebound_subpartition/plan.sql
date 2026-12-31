ALTER TABLE public.t DROP COLUMN old;
INSERT INTO public.t (id, k) VALUES
    ('1', '1');
ALTER TABLE public.t ADD CONSTRAINT t_id CHECK ((id >= 0));
ALTER TABLE public.s DETACH PARTITION public.s_1;
ALTER TABLE public.s ATTACH PARTITION public.s_1 FOR VALUES FROM (0) TO (60);
