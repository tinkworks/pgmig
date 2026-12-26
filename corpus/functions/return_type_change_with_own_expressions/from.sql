-- The partitioned table's column goes for the function it calls, and its partitions' with it: those below m do not call it, or not the same way.
CREATE FUNCTION public.f(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x + 1';
CREATE TABLE public.r (id int, a int, b int GENERATED ALWAYS AS (public.f(a)) STORED) PARTITION BY RANGE (id);
CREATE TABLE public.m PARTITION OF public.r (b GENERATED ALWAYS AS (a * 5) STORED) FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (id);
CREATE TABLE public.m_1 PARTITION OF public.m (b GENERATED ALWAYS AS (public.f(a) * 7) STORED) FOR VALUES FROM (0) TO (10);
CREATE TABLE public.m_2 PARTITION OF public.m (b GENERATED ALWAYS AS (a * 5) STORED) FOR VALUES FROM (10) TO (20);
CREATE TABLE public.r_1 PARTITION OF public.r FOR VALUES FROM (100) TO (200);
ALTER TABLE public.m_2 ALTER COLUMN b SET NOT NULL;
COMMENT ON COLUMN public.m_2.b IS 'five times';
INSERT INTO public.r (id, a) VALUES (1, 3), (11, 3), (101, 3);
