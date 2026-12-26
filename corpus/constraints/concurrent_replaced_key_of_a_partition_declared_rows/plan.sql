ALTER TABLE public.p1 DROP CONSTRAINT p1_key;
INSERT INTO public.p (id, k) VALUES
    ('1', '2');
ALTER TABLE public.p1 ADD CONSTRAINT p1_key UNIQUE (id, k);
