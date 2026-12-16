CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a';
CREATE FUNCTION public.f(a text) RETURNS text LANGUAGE sql AS 'SELECT a';
