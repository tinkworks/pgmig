ALTER TABLE public.r DROP CONSTRAINT r_g_fkey;
DROP INDEX public.t_g_idx;
ALTER TABLE public.t DROP CONSTRAINT t_g_check;
ALTER TABLE public.t DROP CONSTRAINT t_g_key;
DROP VIEW public.v;
ALTER TABLE public.t DROP COLUMN g;
DROP FUNCTION public.f(integer);
CREATE FUNCTION public.f(x integer)
 RETURNS bigint
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
ALTER TABLE public.t ADD COLUMN g integer GENERATED ALWAYS AS (public.f(n)) STORED NOT NULL;
CREATE INDEX t_g_idx ON public.t USING btree (g, n);
CREATE VIEW public.v AS SELECT t.id,
    t.g
   FROM public.t,
    public.one;
ALTER TABLE public.t ADD CONSTRAINT t_g_check CHECK ((g > 0));
ALTER TABLE public.t ADD CONSTRAINT t_g_key UNIQUE (g);
ALTER TABLE public.r ADD CONSTRAINT r_g_fkey FOREIGN KEY (g) REFERENCES public.t(g);
COMMENT ON COLUMN public.t.g IS 'from n';
