CREATE TABLE public.s PARTITION OF public.p FOR VALUES FROM (20) TO (30);
DROP INDEX public.pg;
DROP INDEX public.pi;
ALTER TABLE public.p DROP CONSTRAINT pc;
ALTER TABLE public.p DROP COLUMN g;
ALTER TABLE public.p ALTER COLUMN n DROP DEFAULT;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.p ALTER COLUMN n SET DEFAULT public.f(1);
ALTER TABLE public.p ADD COLUMN g integer GENERATED ALWAYS AS (public.f(n)) STORED;
CREATE INDEX pg ON public.p USING btree (g);
CREATE INDEX pi ON public.p USING btree (public.f(n));
CREATE INDEX s_g2 ON public.s USING btree (g, n);
ALTER TABLE public.p ADD CONSTRAINT pc CHECK ((public.f(n) > 0));
ALTER TABLE public.p DETACH PARTITION public.q;
ALTER TABLE public.p ATTACH PARTITION public.q FOR VALUES FROM (0) TO (20);
