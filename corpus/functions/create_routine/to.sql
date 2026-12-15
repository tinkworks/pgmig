CREATE FUNCTION public.add(a integer, b integer) RETURNS integer
LANGUAGE sql IMMUTABLE STRICT AS 'SELECT a + b';
COMMENT ON FUNCTION public.add(integer, integer) IS 'sum';
CREATE PROCEDURE public.noop(a integer) LANGUAGE sql AS 'SELECT 1';
COMMENT ON PROCEDURE public.noop(integer) IS 'does nothing';
