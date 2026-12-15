DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.people, unnest(moods) AS pgmig_value WHERE pgmig_value::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum public.mood value ok is still used by public.people.moods'; END IF; END $$;
CREATE TYPE public.mood_pgmig_new AS ENUM ('sad', 'happy');
ALTER TABLE public.people ALTER COLUMN moods DROP DEFAULT;
ALTER TABLE public.people ALTER COLUMN moods TYPE public.mood_pgmig_new[] USING moods::text[]::public.mood_pgmig_new[];
DROP TYPE public.mood;
ALTER TYPE public.mood_pgmig_new RENAME TO mood;
ALTER TABLE public.people ALTER COLUMN moods SET DEFAULT '{sad}'::public.mood[];
