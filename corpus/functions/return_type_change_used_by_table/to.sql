CREATE FUNCTION public.f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.u (id int PRIMARY KEY, n int CHECK (public.f(n) > 0), m int DEFAULT public.f(1));
INSERT INTO public.u (id, n) VALUES (1, 1);
