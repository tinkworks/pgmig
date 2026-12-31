ALTER TABLE public.old_t RENAME TO t;
ALTER TABLE public.t RENAME COLUMN old_id TO id;
ALTER TABLE public.t RENAME CONSTRAINT old_t_old_id_not_null TO t_id_not_null;
ALTER TABLE public.t RENAME CONSTRAINT old_t_k_not_null TO t_k_not_null;
DROP TABLE public.r_1;
DROP TABLE public.r;
CREATE TABLE public.r_new PARTITION OF public.t FOR VALUES FROM (100) TO (300);
DROP TABLE public.s_1;
CREATE TABLE public.s_3 PARTITION OF public.s FOR VALUES FROM ('-50') TO (50);
INSERT INTO public.t (id, k) VALUES
    ('1', '10'),
    ('101', '20');
