DROP TABLE public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (100) TO (200);
CREATE FUNCTION public.f()
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT count(*) FROM public.t_2$function$;
