ALTER TABLE public.t RENAME CONSTRAINT x TO pgmig_not_null_a;
ALTER TABLE public.t RENAME CONSTRAINT y TO x;
ALTER TABLE public.t RENAME CONSTRAINT pgmig_not_null_a TO y;
ALTER TABLE public.u RENAME CONSTRAINT w TO pgmig_not_null_gone;
ALTER TABLE public.u RENAME CONSTRAINT u_a_not_null TO w;
ALTER TABLE public.u RENAME CONSTRAINT z TO pgmig_not_null_loose;
ALTER TABLE public.u ADD COLUMN b integer DEFAULT 1 CONSTRAINT z NOT NULL;
ALTER TABLE public.u ALTER COLUMN loose DROP NOT NULL;
ALTER TABLE public.u DROP COLUMN gone;
