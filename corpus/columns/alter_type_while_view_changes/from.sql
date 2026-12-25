CREATE TABLE public.t (id int, name text);
CREATE TABLE public.one (k int);
CREATE VIEW public.v AS SELECT t.name FROM public.t, public.one WHERE t.id > one.k;
CREATE VIEW public.gone AS SELECT t.id FROM public.t, public.one;
CREATE VIEW public.moves AS SELECT 1 AS n FROM public.gone;
