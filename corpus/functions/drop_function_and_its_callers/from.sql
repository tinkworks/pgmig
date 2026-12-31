CREATE FUNCTION public.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE DOMAIN public.d AS int DEFAULT public.f(1) CONSTRAINT d_check CHECK (public.f(VALUE) > 0);
CREATE TABLE public.gone (n int CHECK (public.f(n) > 0));
CREATE INDEX gone_f ON public.gone (public.f(n));
CREATE TABLE public.t (
  id int DEFAULT public.f(1),
  n int CONSTRAINT t_n_check CHECK (public.f(n) > 0),
  g int GENERATED ALWAYS AS (public.f(n)) STORED
);
CREATE INDEX t_f ON public.t (public.f(n));
CREATE TYPE public.pair AS (a int, b int);
CREATE FUNCTION public.h(x public.pair) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT (x).a';
CREATE TABLE public.pairs (a public.pair CHECK (public.h(a) > 0));
