ALTER TABLE public.p ALTER COLUMN n DROP DEFAULT;
ALTER TABLE public.p ALTER COLUMN m DROP DEFAULT;
DROP FUNCTION public.g(integer);
ALTER TABLE public.p DETACH PARTITION public.p_1;
CREATE TABLE public.p_2 PARTITION OF public.p FOR VALUES FROM (0) TO (10);
CREATE OR REPLACE VIEW public.v AS SELECT count(*) AS n
   FROM public.p_2;
DROP TABLE public.p_1;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.p ALTER COLUMN n SET DEFAULT public.f(1);
