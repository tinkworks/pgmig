ALTER TABLE public.g ALTER COLUMN n DROP DEFAULT;
ALTER TABLE public.p DETACH PARTITION public.p_1;
DROP TABLE public.p_1;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.g ALTER COLUMN n SET DEFAULT public.f(1);
ALTER TABLE public.p DETACH PARTITION public.p_2;
ALTER TABLE public.p ATTACH PARTITION public.p_2 FOR VALUES FROM (10) TO (30);
