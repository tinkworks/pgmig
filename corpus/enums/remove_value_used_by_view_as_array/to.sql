-- Only the view's column definition list names the type, as an array.
CREATE TYPE public.e1 AS ENUM ('blue');
CREATE TABLE public.t (c public.e1);
CREATE TABLE public.one (k integer);
CREATE VIEW public.listed AS SELECT r.x::text AS x FROM public.one, json_to_record('{}') AS r(x public.e1[]);
