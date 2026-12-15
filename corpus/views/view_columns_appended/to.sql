CREATE TABLE public.t (id int, name text);
CREATE VIEW public.v AS SELECT 1 AS id, 2 AS extra FROM public.t;
