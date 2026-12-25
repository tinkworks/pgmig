DROP VIEW public.listed;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.t WHERE c::text = 'teal') THEN RAISE EXCEPTION 'pgmig: enum public.e1 value teal is still used by public.t.c'; END IF; END $$;
CREATE TYPE public.e1_pgmig_new AS ENUM ('blue');
ALTER TABLE public.t ALTER COLUMN c TYPE public.e1_pgmig_new USING c::text::public.e1_pgmig_new;
DROP TYPE public.e1;
ALTER TYPE public.e1_pgmig_new RENAME TO e1;
CREATE VIEW public.listed AS SELECT r.x::text AS x
   FROM public.one,
    json_to_record('{}'::json) r(x public.e1[]);
