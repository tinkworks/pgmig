CREATE TABLE public.items (id integer PRIMARY KEY);
CREATE FUNCTION public.total() RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint';
