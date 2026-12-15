DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.c WHERE m::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum public.mood value ok is still used by public.c.m'; END IF; END $$;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.o WHERE m::text = 'ok') THEN RAISE EXCEPTION 'pgmig: enum public.mood value ok is still used by public.o.m'; END IF; END $$;
CREATE TYPE public.mood_pgmig_new AS ENUM ('sad', 'happy');
ALTER TABLE public.c DROP CONSTRAINT c_m_fkey;
ALTER TABLE public.c ALTER COLUMN m TYPE public.mood_pgmig_new USING m::text::public.mood_pgmig_new;
ALTER TABLE public.o ALTER COLUMN m TYPE public.mood_pgmig_new USING m::text::public.mood_pgmig_new;
DROP TYPE public.mood;
ALTER TYPE public.mood_pgmig_new RENAME TO mood;
ALTER TABLE public.c ADD CONSTRAINT c_m_fkey FOREIGN KEY (m) REFERENCES public.o(m);
