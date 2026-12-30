ALTER TABLE public.t DROP COLUMN old;
INSERT INTO public.t (id, k, n) VALUES
    ('1', '1', '1');
ALTER TABLE public.t ALTER COLUMN n SET NOT NULL;
CREATE INDEX t_k_idx ON public.t USING btree (k);
ALTER TABLE public.s DETACH PARTITION public.s_1;
ALTER TABLE public.s ATTACH PARTITION public.s_1 FOR VALUES FROM (0) TO (60);
