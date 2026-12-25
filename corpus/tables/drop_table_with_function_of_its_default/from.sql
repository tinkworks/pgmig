CREATE TABLE public.pos (id integer, n integer);
CREATE FUNCTION public.next_pos(p public.pos) RETURNS integer LANGUAGE sql AS 'SELECT 1';
ALTER TABLE public.pos ALTER COLUMN n SET DEFAULT public.next_pos(NULL::public.pos);
CREATE TABLE public.kept (id integer);
