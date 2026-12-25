CREATE TABLE public.t (id bigint, name text);
CREATE VIEW public.v AS SELECT name FROM public.t WHERE id > 2;
CREATE VIEW public.moves AS SELECT 1 AS n FROM public.t WHERE id > 3;
