ALTER TABLE public.u DROP COLUMN g;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.u ADD COLUMN g integer GENERATED ALWAYS AS (public.f(n)) STORED;
ALTER TABLE public.u1 ALTER COLUMN g SET NOT NULL;
ALTER TABLE public.u1 RENAME CONSTRAINT u1_g_not_null TO q;
