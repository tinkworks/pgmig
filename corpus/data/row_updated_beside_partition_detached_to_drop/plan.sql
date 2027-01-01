CREATE TABLE public.p_2 PARTITION OF public.p FOR VALUES FROM (10) TO (20);
CREATE OR REPLACE VIEW public.v AS SELECT count(*) AS n
   FROM public.p_2;
ALTER TABLE public.p DETACH PARTITION public.p_1;
DROP TABLE public.p_1;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.p ADD COLUMN c bigint DEFAULT public.f(1);
UPDATE public.p SET k = '15' WHERE id = '1';
