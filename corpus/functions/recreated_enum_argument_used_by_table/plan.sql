DROP INDEX public.t_f;
ALTER TABLE public.t DROP CONSTRAINT t_m_check;
ALTER TABLE public.t DROP COLUMN g;
ALTER TABLE public.t ALTER COLUMN k DROP DEFAULT;
DROP FUNCTION public.f(public.mood);
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.t WHERE m::text = 'b') THEN RAISE EXCEPTION 'pgmig: enum public.mood value b is still used by public.t.m'; END IF; END $$;
CREATE TYPE public.mood_pgmig_new AS ENUM ('c', 'a');
ALTER TABLE public.t ALTER COLUMN m DROP DEFAULT;
ALTER TABLE public.t ALTER COLUMN m TYPE public.mood_pgmig_new USING m::text::public.mood_pgmig_new;
DROP TYPE public.mood;
ALTER TYPE public.mood_pgmig_new RENAME TO mood;
ALTER TABLE public.t ALTER COLUMN m SET DEFAULT 'a'::public.mood;
CREATE FUNCTION public.f(m public.mood)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT 1$function$;
ALTER TABLE public.t ALTER COLUMN k SET DEFAULT public.f('a'::public.mood);
ALTER TABLE public.t ADD COLUMN g integer GENERATED ALWAYS AS (public.f(m)) STORED;
CREATE INDEX t_f ON public.t USING btree (public.f(m));
ALTER TABLE public.t ADD CONSTRAINT t_m_check CHECK ((public.f(m) > 0));
