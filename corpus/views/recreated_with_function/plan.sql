DROP VIEW public.caller;
DROP FUNCTION public.rows_of();
DROP VIEW public.base;
CREATE VIEW public.base AS SELECT t.id
   FROM public.t,
    public.one;
CREATE FUNCTION public.rows_of()
 RETURNS SETOF public.base
 LANGUAGE sql
AS $function$SELECT id FROM public.t$function$;
CREATE VIEW public.caller AS SELECT 1 AS n
   FROM public.rows_of() r(id);
