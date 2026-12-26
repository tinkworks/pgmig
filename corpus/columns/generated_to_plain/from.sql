CREATE FUNCTION public.twice(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT $1 * 2';
CREATE TABLE public.t (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 2) STORED);
INSERT INTO public.t (id, a) VALUES (1, 3);
-- What the expression uses goes or changes with it.
CREATE TABLE public.source_dropped (id int, a int, b int GENERATED ALWAYS AS (a * 2) STORED);
CREATE TABLE public.source_retyped (id int, a int, b int GENERATED ALWAYS AS (a * 2) STORED);
CREATE TABLE public.function_dropped (id int, a int, b int GENERATED ALWAYS AS (public.twice(a)) STORED);
-- The column gets what a generated one cannot have.
CREATE TABLE public.defaulted (id int, a int, b int GENERATED ALWAYS AS (a * 2) STORED);
CREATE TABLE public.identified (id int, a int NOT NULL, b int NOT NULL GENERATED ALWAYS AS (a * 2) STORED);
CREATE TABLE public.retyped (id int, a int, b text GENERATED ALWAYS AS ((a * 2)::text) STORED);
INSERT INTO public.retyped (id, a) VALUES (1, 3);
