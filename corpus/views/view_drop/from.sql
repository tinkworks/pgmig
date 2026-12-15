CREATE TABLE public.t (id int);
CREATE VIEW public.v AS SELECT id FROM public.t;
CREATE VIEW public.v2 AS SELECT id FROM public.v;
