CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a';
CREATE PROCEDURE public.p(a integer) LANGUAGE sql AS 'SELECT 1';
