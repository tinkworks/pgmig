CREATE FUNCTION public.f() RETURNS integer LANGUAGE sql
SET search_path = public, pg_catalog
SET work_mem = '64MB'
AS 'SELECT 1';
