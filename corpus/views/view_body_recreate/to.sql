CREATE TABLE public.t (id int, name text);
CREATE VIEW public.v AS SELECT id, id::text AS label FROM public.t;
