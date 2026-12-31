CREATE FUNCTION public.f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE DOMAIN public.d AS int DEFAULT public.f(1) CONSTRAINT d_check CHECK (public.f(VALUE) > 0);
CREATE TABLE public.t (id int, a public.d);
INSERT INTO public.t (id) VALUES (1);
