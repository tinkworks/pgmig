CREATE PROCEDURE public.p(a integer) LANGUAGE sql SECURITY DEFINER SET search_path = public AS 'SELECT 2';
COMMENT ON PROCEDURE public.p(integer) IS 'proc';
