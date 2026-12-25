CREATE TABLE public.t (id int, name text);
CREATE VIEW public.base AS SELECT id, name FROM public.t;
CREATE FUNCTION public.rows_of() RETURNS SETOF public.base LANGUAGE sql AS 'SELECT * FROM public.t';
CREATE VIEW public.caller AS SELECT 1 AS n FROM public.rows_of() AS r;
