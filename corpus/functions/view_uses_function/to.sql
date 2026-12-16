CREATE TABLE public.t (id integer);
CREATE FUNCTION public.fn(x integer) RETURNS integer LANGUAGE sql AS 'SELECT x + 1';
CREATE VIEW public.v AS SELECT public.fn(1) AS id;
