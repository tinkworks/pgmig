CREATE TABLE public.items (id integer PRIMARY KEY);
CREATE FUNCTION public.total() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM public.items';
CREATE FUNCTION public.first_id() RETURNS integer LANGUAGE sql AS 'SELECT min(id) FROM public.items';
