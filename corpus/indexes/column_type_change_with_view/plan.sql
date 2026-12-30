DROP INDEX public.i;
DROP VIEW public.v;
ALTER TABLE public.t ALTER COLUMN c TYPE text;
CREATE INDEX i ON public.t USING btree (c) WHERE (c > '1'::text);
CREATE VIEW public.v AS SELECT t.c
   FROM public.t,
    public.one;
