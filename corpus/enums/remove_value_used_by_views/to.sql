-- The functions and views that use the type go before it is recreated and come back after.
CREATE TYPE public.e1 AS ENUM ('blue', 'cyan');
CREATE TABLE public.t8 (c5 public.e1, c6 public.e1);
CREATE FUNCTION public.first_of(a public.e1, b public.e1) RETURNS public.e1 LANGUAGE sql AS 'SELECT COALESCE(a, b)';
CREATE VIEW public.changes AS SELECT c6, c5 FROM public.t8 WHERE c6 IS NOT NULL;
CREATE VIEW public.calls AS SELECT public.first_of(c5, c6) IS NULL AS empty FROM public.t8;
CREATE MATERIALIZED VIEW public.stored AS SELECT c5 FROM public.t8;
