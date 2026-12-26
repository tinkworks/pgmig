ALTER TABLE public.r DROP COLUMN b;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.r ADD COLUMN b integer GENERATED ALWAYS AS (public.f(a)) STORED;
ALTER TABLE public.m ALTER COLUMN b SET EXPRESSION AS ((a * 5));
ALTER TABLE public.m_1 ALTER COLUMN b SET EXPRESSION AS ((public.f(a) * 7));
ALTER TABLE public.m_2 ALTER COLUMN b SET NOT NULL;
COMMENT ON COLUMN public.m_2.b IS 'five times';
