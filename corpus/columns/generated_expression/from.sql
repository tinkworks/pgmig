CREATE TABLE public.t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 2) STORED);
CREATE INDEX t_b ON public.t (b);
CREATE VIEW public.v AS SELECT b FROM public.t;
INSERT INTO public.t (id, a) VALUES (1, 3);
-- What the expressions use comes and goes.
CREATE TABLE public.sources (id int, gone int, wider int, "Kept one" int, b int GENERATED ALWAYS AS (gone + "Kept one") STORED);
-- The new values are null in one, and were in the other.
CREATE TABLE public.to_null (a int, b int NOT NULL GENERATED ALWAYS AS (coalesce(a, 0)) STORED);
CREATE TABLE public.to_not_null (a int, b int GENERATED ALWAYS AS (a) STORED);
INSERT INTO public.to_null (a) VALUES (NULL);
INSERT INTO public.to_not_null (a) VALUES (NULL);
