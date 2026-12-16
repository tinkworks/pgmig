CREATE FUNCTION public.compute(a integer, b integer) RETURNS integer
LANGUAGE sql IMMUTABLE STRICT SECURITY DEFINER PARALLEL SAFE COST 5
SET search_path = public
AS 'SELECT a + b';
COMMENT ON FUNCTION public.compute(integer, integer) IS 'sum';
