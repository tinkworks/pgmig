CREATE TYPE public.mood_pgmig_new AS ENUM ('happy', 'ok', 'sad');
ALTER TABLE public.people ALTER COLUMN mood DROP DEFAULT;
ALTER TABLE public.people ALTER COLUMN mood TYPE public.mood_pgmig_new USING mood::text::public.mood_pgmig_new;
DROP TYPE public.mood;
ALTER TYPE public.mood_pgmig_new RENAME TO mood;
ALTER TABLE public.people ALTER COLUMN mood SET DEFAULT 'ok'::public.mood;
