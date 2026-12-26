-- What calls the function is edited too, or printed with another cast for its new return type: no expression can be set in place.
CREATE FUNCTION public.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.t (
  id int,
  n int,
  same int GENERATED ALWAYS AS (public.f(n) + 1) STORED,
  edited int GENERATED ALWAYS AS (public.f(n) * 2) STORED
);
CREATE INDEX t_same ON public.t (same);
INSERT INTO public.t (id, n) VALUES (1, 4);
