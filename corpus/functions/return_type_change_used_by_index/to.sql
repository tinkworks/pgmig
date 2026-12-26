CREATE FUNCTION public.f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.t (id int NOT NULL, n int NOT NULL);
CREATE INDEX t_f ON public.t (public.f(n));
COMMENT ON INDEX public.t_f IS 'by f';
CREATE UNIQUE INDEX t_id ON public.t (id) WHERE public.f(n) > 0;
CREATE INDEX t_plain ON public.t (n);
CREATE MATERIALIZED VIEW public.m AS SELECT t.n FROM public.t;
CREATE INDEX m_f ON public.m (public.f(n));
