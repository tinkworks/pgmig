CREATE OR REPLACE VIEW public.kept AS SELECT y.id
   FROM public.y,
    public.z;
DROP VIEW public.v;
DROP TABLE public.x;
DO $$ BEGIN IF EXISTS (SELECT 1 FROM public.y WHERE k::text = 'b') THEN RAISE EXCEPTION 'pgmig: enum public.e value b is still used by public.y.k'; END IF; END $$;
CREATE TYPE public.e_pgmig_new AS ENUM ('a');
ALTER TABLE public.y ALTER COLUMN k TYPE public.e_pgmig_new USING k::text::public.e_pgmig_new;
DROP TYPE public.e;
ALTER TYPE public.e_pgmig_new RENAME TO e;
CREATE VIEW public.v AS SELECT y.id
   FROM public.y,
    public.z
  WHERE y.k IS NOT NULL;
