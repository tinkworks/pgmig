CREATE TABLE public.t (id int, name text);
CREATE VIEW public.base AS SELECT id, name FROM public.t;
CREATE VIEW public.reader AS SELECT id FROM public.base;
CREATE MATERIALIZED VIEW public.stored AS SELECT id FROM public.reader;
