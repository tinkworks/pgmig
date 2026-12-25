DROP VIEW public.reads_a;
DROP VIEW public.reads_b;
DROP TABLE public.a;
CREATE SEQUENCE public.a;
CREATE VIEW public.reads_a AS SELECT a.last_value
   FROM public.a,
    public.one;
DROP SEQUENCE public.b;
CREATE TABLE public.b (
    last_value bigint
);
CREATE VIEW public.reads_b AS SELECT b.last_value
   FROM public.b,
    public.one;
