CREATE FUNCTION public.f(a integer) RETURNS integer LANGUAGE sql AS 'SELECT a';
COMMENT ON FUNCTION public.f(integer) IS 'old';
CREATE PROCEDURE public.p(a integer) LANGUAGE sql AS 'SELECT 1';
COMMENT ON PROCEDURE public.p(integer) IS 'old proc';
