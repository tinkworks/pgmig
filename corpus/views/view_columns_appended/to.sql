CREATE TABLE public.t (id int, name text);
CREATE VIEW public.v AS SELECT id, name, id + 1 AS extra FROM public.t;
