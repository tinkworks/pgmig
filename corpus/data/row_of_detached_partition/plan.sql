ALTER TABLE public.t DETACH PARTITION public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (0) TO (200);
INSERT INTO public.t (id) VALUES
    ('1');
ALTER TABLE public.t_1 RENAME CONSTRAINT t_id_not_null TO t_1_id_not_null;
