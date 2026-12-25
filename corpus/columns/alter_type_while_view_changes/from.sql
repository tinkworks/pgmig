CREATE TABLE public.t (id int, name text);
CREATE VIEW public.v AS SELECT name FROM public.t WHERE id > 1;
CREATE VIEW public.gone AS SELECT id FROM public.t;
CREATE VIEW public.moves AS SELECT 1 AS n FROM public.gone;
