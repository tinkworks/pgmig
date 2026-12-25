DROP VIEW public.reads_a;
DROP VIEW public.reads_b;
DROP TABLE public.a;
CREATE SEQUENCE public.a;
CREATE VIEW public.reads_a AS SELECT last_value
   FROM public.a;
DROP SEQUENCE public.b;
CREATE TABLE public.b (
    last_value bigint
);
CREATE VIEW public.reads_b AS SELECT last_value
   FROM public.b;
