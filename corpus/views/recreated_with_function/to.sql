-- The function returns base's rows, so it goes and comes back with base, and so does the view that calls it.
CREATE TABLE public.t (id int, name text);
CREATE TABLE public.one (k int);
CREATE VIEW public.base AS SELECT t.id FROM public.t, public.one;
CREATE FUNCTION public.rows_of() RETURNS SETOF public.base LANGUAGE sql AS 'SELECT id FROM public.t';
CREATE VIEW public.caller AS SELECT 1 AS n FROM public.rows_of() AS r;
