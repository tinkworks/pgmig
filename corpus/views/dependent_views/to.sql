CREATE TABLE public.t (id int);
CREATE VIEW public.z AS SELECT 1 AS n FROM public.t;
CREATE VIEW public.a AS SELECT 1 AS n FROM public.z;
