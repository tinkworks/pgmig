-- A column of base goes, which CREATE OR REPLACE VIEW cannot do: the views over base go and come back with it.
CREATE TABLE public.t (id int, name text);
CREATE TABLE public.one (k int);
CREATE VIEW public.base AS SELECT t.id FROM public.t, public.one;
CREATE VIEW public.reader AS SELECT base.id FROM public.base, public.one;
CREATE MATERIALIZED VIEW public.stored AS SELECT reader.id FROM public.reader, public.one;
