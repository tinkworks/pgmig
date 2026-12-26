CREATE OR REPLACE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 2$function$;
SET CONSTRAINTS ALL IMMEDIATE;
ALTER TABLE public.p DETACH PARTITION public.p2;
ALTER TABLE public.p1 REPLICA IDENTITY FULL;
UPDATE public.p SET n = n;
ALTER TABLE public.p1 REPLICA IDENTITY DEFAULT;
CREATE MATERIALIZED VIEW public.m AS SELECT p1.n,
    p1.g
   FROM public.p1,
    public.one WITH DATA;
CREATE OR REPLACE VIEW public.v AS SELECT m.n,
    m.g
   FROM public.m,
    public.one;
DROP TABLE public.p2;
