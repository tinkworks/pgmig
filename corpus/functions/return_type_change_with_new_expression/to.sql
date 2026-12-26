CREATE FUNCTION public.f(x int) RETURNS numeric LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.t (
  id int,
  n int,
  same int GENERATED ALWAYS AS (public.f(n) + 1) STORED,
  edited int GENERATED ALWAYS AS (public.f(n) * 3) STORED
);
CREATE INDEX t_same ON public.t (same);
