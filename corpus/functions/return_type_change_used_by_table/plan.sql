ALTER TABLE public.u DROP CONSTRAINT u_n_check;
ALTER TABLE public.u ALTER COLUMN m DROP DEFAULT;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.u ALTER COLUMN m SET DEFAULT public.f(1);
ALTER TABLE public.u ADD CONSTRAINT u_n_check CHECK ((public.f(n) > 0));
