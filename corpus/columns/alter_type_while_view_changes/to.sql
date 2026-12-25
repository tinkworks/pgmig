CREATE TABLE public.t (id bigint, name text);
CREATE TABLE public.one (k int);
CREATE VIEW public.v AS SELECT t.name FROM public.t, public.one WHERE t.id > 2;
CREATE VIEW public.moves AS SELECT 1 AS n FROM public.t, public.one WHERE t.id > one.k;
