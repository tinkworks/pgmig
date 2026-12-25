-- A column of base goes, which CREATE OR REPLACE VIEW cannot do: the views over base go and come back with it.
CREATE TABLE public.t (id int, name text);
CREATE VIEW public.base AS SELECT id FROM public.t;
CREATE VIEW public.reader AS SELECT id FROM public.base;
CREATE MATERIALIZED VIEW public.stored AS SELECT id FROM public.reader;
