DROP INDEX public.p_f;
ALTER TABLE public.p DROP CONSTRAINT p_n_check;
DROP INDEX public.p_1_g;
ALTER TABLE public.p DROP COLUMN g;
ALTER TABLE public.p ALTER COLUMN n DROP DEFAULT;
ALTER TABLE public.p_2 ALTER COLUMN n DROP DEFAULT;
ALTER TABLE public.p_2 ALTER COLUMN m DROP DEFAULT;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.p ALTER COLUMN n SET DEFAULT public.f(0);
ALTER TABLE public.p ADD COLUMN g integer GENERATED ALWAYS AS (public.f(m)) STORED;
ALTER TABLE public.p_1 ALTER COLUMN n SET DEFAULT 7;
ALTER TABLE public.p_2 ALTER COLUMN n SET DEFAULT public.f(3);
ALTER TABLE public.p_2 ALTER COLUMN m SET DEFAULT public.f(4);
ALTER TABLE public.p_2 ALTER COLUMN g SET NOT NULL;
CREATE INDEX p_f ON public.p USING btree (public.f(n));
CREATE INDEX p_1_g ON public.p_1 USING btree (g);
ALTER TABLE public.p ADD CONSTRAINT p_n_check CHECK ((public.f(n) > 0));
COMMENT ON COLUMN public.p_2.g IS 'the second';
