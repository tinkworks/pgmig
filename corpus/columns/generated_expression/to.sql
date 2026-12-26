CREATE TABLE public.t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 3) STORED);
CREATE INDEX t_b ON public.t (b);
CREATE VIEW public.v AS SELECT b FROM public.t;
CREATE TABLE public.sources (
    id int, wider bigint, "Kept one" int, b int GENERATED ALWAYS AS ("Kept one" + added + (wider % 5)::int) STORED, added int
);
CREATE TABLE public.to_null (a int, b int GENERATED ALWAYS AS (a) STORED);
CREATE TABLE public.to_not_null (a int, b int NOT NULL GENERATED ALWAYS AS (coalesce(a, 0)) STORED);
