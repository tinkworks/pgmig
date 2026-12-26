CREATE FUNCTION public.f()
 RETURNS integer
 LANGUAGE sql
AS $function$SELECT 1 /* a column of v */$function$;
DROP TABLE public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (0) TO (200);
CREATE VIEW public.v AS SELECT id,
    public.f() AS one
   FROM public.t_2;
