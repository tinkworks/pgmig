DROP TABLE public.t_1;
CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (0) TO (200);
CREATE VIEW public.v AS SELECT count(*) AS n
   FROM public.t_2;
CREATE OR REPLACE FUNCTION public.b()
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT count(*) FROM PUBLIC.T_2$function$;
CREATE FUNCTION public.c()
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT n FROM "public"."v"$function$;
CREATE OR REPLACE FUNCTION public.a()
 RETURNS bigint
 LANGUAGE sql
AS $function$SELECT public.c()$function$;
CREATE OR REPLACE PROCEDURE public.p()
 LANGUAGE sql
AS $procedure$DELETE FROM public.t_2$procedure$;
