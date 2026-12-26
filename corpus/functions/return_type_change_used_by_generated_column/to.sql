CREATE FUNCTION public.f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.t (
  id int PRIMARY KEY,
  n int NOT NULL,
  g int NOT NULL GENERATED ALWAYS AS (public.f(n)) STORED,
  CONSTRAINT t_g_key UNIQUE (g),
  CONSTRAINT t_g_check CHECK (g > 0)
);
COMMENT ON COLUMN public.t.g IS 'from n';
CREATE INDEX t_g_idx ON public.t (g, n);
CREATE TABLE public.r (g int CONSTRAINT r_g_fkey REFERENCES public.t (g));
CREATE TABLE public.one (k int);
-- It reads two relations: Postgres 15 qualifies the columns of a view over one, later versions do not.
CREATE VIEW public.v AS SELECT t.id, t.g FROM public.t, public.one;
INSERT INTO public.one VALUES (1);
INSERT INTO public.t (id, n) VALUES (1, 1), (2, 5);
INSERT INTO public.r VALUES (2), (6);
