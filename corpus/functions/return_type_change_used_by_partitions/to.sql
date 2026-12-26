CREATE FUNCTION public.f(x int) RETURNS bigint LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.p (
  id int NOT NULL,
  n int DEFAULT public.f(0) CONSTRAINT p_n_check CHECK (public.f(n) > 0),
  m int,
  g int GENERATED ALWAYS AS (public.f(m)) STORED
) PARTITION BY RANGE (id);
CREATE TABLE public.p_1 PARTITION OF public.p FOR VALUES FROM (0) TO (10);
CREATE TABLE public.p_2 PARTITION OF public.p FOR VALUES FROM (10) TO (20);
ALTER TABLE public.p_1 ALTER COLUMN n SET DEFAULT 7;
ALTER TABLE public.p_2 ALTER COLUMN n SET DEFAULT public.f(3);
ALTER TABLE public.p_2 ALTER COLUMN m SET DEFAULT public.f(4);
ALTER TABLE public.p_2 ALTER COLUMN g SET NOT NULL;
COMMENT ON COLUMN public.p_2.g IS 'the second';
CREATE INDEX p_f ON public.p (public.f(n));
CREATE INDEX p_1_g ON public.p_1 (g);
INSERT INTO public.p (id, m) VALUES (1, 1), (11, 1);
