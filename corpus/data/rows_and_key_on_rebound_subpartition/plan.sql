INSERT INTO public.t (id, k) VALUES
    ('1', '1');
INSERT INTO public.x (id) VALUES
    ('1');
ALTER TABLE public.s_1 ADD CONSTRAINT s_1_k_fkey FOREIGN KEY (k) REFERENCES public.x(id);
ALTER TABLE public.s DETACH PARTITION public.s_1;
ALTER TABLE public.s ATTACH PARTITION public.s_1 FOR VALUES FROM (0) TO (60);
