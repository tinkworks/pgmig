DROP VIEW public.calls;
DROP VIEW public.changes;
DROP MATERIALIZED VIEW public.stored;
DROP FUNCTION public.first_of(public.e1, public.e1);
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.t8 WHERE c5::text = 'teal') THEN RAISE EXCEPTION 'pgmig: enum public.e1 value teal is still used by public.t8.c5'; END IF; END $$;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.t8 WHERE c6::text = 'teal') THEN RAISE EXCEPTION 'pgmig: enum public.e1 value teal is still used by public.t8.c6'; END IF; END $$;
CREATE TYPE public.e1_pgmig_new AS ENUM ('blue', 'cyan');
ALTER TABLE public.t8 ALTER COLUMN c5 TYPE public.e1_pgmig_new USING c5::text::public.e1_pgmig_new;
ALTER TABLE public.t8 ALTER COLUMN c6 TYPE public.e1_pgmig_new USING c6::text::public.e1_pgmig_new;
DROP TYPE public.e1;
ALTER TYPE public.e1_pgmig_new RENAME TO e1;
CREATE VIEW public.changes AS SELECT t8.c6,
    t8.c5
   FROM public.t8,
    public.one
  WHERE t8.c6 IS NOT NULL;
CREATE MATERIALIZED VIEW public.stored AS SELECT t8.c5
   FROM public.t8,
    public.one WITH DATA;
CREATE FUNCTION public.first_of(a public.e1, b public.e1)
 RETURNS public.e1
 LANGUAGE sql
AS $function$SELECT COALESCE(a, b)$function$;
CREATE VIEW public.calls AS SELECT public.first_of(t8.c5, t8.c6) IS NULL AS empty
   FROM public.t8,
    public.one;
