CREATE FUNCTION public.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE DOMAIN public.d AS int DEFAULT public.f(1) CONSTRAINT d_check CHECK (public.f(VALUE) > 0);
CREATE TABLE public.t (n int CONSTRAINT t_n_check CHECK (public.f(n) > 0), a public.d);
CREATE INDEX t_f ON public.t (public.f(n));
CREATE FUNCTION public.known(x int) RETURNS boolean LANGUAGE sql BEGIN ATOMIC SELECT EXISTS (SELECT 1 FROM public.t WHERE t.n = x); END;
ALTER TABLE public.t ADD CONSTRAINT t_known CHECK (public.known(n) OR n > 0);
