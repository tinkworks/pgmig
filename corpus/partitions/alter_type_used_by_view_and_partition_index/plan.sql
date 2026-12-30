DROP INDEX public.i;
DROP VIEW public.v;
ALTER TABLE public.p ALTER COLUMN c TYPE text;
CREATE INDEX i ON public.p11 USING btree (c) WHERE (c > '1'::text);
CREATE VIEW public.v AS SELECT c
   FROM public.p1;
