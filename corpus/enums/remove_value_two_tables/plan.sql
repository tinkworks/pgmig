DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.people WHERE mood::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum public.mood value ok is still used by public.people.mood'; END IF; END $$;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.tickets WHERE mood::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum public.mood value ok is still used by public.tickets.mood'; END IF; END $$;
CREATE TYPE public.mood_pgmig_new AS ENUM ('sad', 'happy');
ALTER TABLE public.people ALTER COLUMN mood DROP DEFAULT;
ALTER TABLE public.people ALTER COLUMN mood TYPE public.mood_pgmig_new USING mood::text::public.mood_pgmig_new;
ALTER TABLE public.tickets ALTER COLUMN mood TYPE public.mood_pgmig_new USING mood::text::public.mood_pgmig_new;
DROP TYPE public.mood;
ALTER TYPE public.mood_pgmig_new RENAME TO mood;
ALTER TABLE public.people ALTER COLUMN mood SET DEFAULT 'sad'::public.mood;
