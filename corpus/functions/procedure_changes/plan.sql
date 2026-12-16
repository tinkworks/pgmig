CREATE OR REPLACE PROCEDURE public.p(a integer)
 LANGUAGE sql
 SECURITY DEFINER
 SET search_path TO 'public'
AS $procedure$SELECT 2$procedure$;
COMMENT ON PROCEDURE public.p(integer) IS 'proc';
