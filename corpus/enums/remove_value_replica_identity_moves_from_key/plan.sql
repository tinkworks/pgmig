CREATE UNIQUE INDEX t_m ON public.t USING btree (m);
ALTER TABLE public.t REPLICA IDENTITY USING INDEX t_m;
ALTER TABLE public.t DROP CONSTRAINT t_key;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.t WHERE m::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum public.mood value ok is still used by public.t.m'; END IF; END $$;
CREATE TYPE public.mood_pgmig_new AS ENUM ('sad', 'happy');
ALTER TABLE public.t ALTER COLUMN m TYPE public.mood_pgmig_new USING m::text::public.mood_pgmig_new;
DROP TYPE public.mood;
ALTER TYPE public.mood_pgmig_new RENAME TO mood;
