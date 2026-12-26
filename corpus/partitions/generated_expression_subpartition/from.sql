-- A partition and its own partition, each with an expression of its own: a change to r reaches both, and one to m reaches m_1.
CREATE TABLE public.r (id int, a int, b int GENERATED ALWAYS AS (a * 2) STORED) PARTITION BY RANGE (id);
CREATE TABLE public.m PARTITION OF public.r (b GENERATED ALWAYS AS (a * 5) STORED) FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (id);
CREATE TABLE public.m_1 PARTITION OF public.m (b GENERATED ALWAYS AS (a * 7) STORED) FOR VALUES FROM (0) TO (10);
CREATE TABLE public.m_2 PARTITION OF public.m (b GENERATED ALWAYS AS (a * 5) STORED) FOR VALUES FROM (10) TO (20);
INSERT INTO public.r (id, a) VALUES (1, 3), (11, 3);
