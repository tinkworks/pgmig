CREATE TABLE public.p (id int, a int, b int GENERATED ALWAYS AS (a * 2) STORED) PARTITION BY RANGE (id);
CREATE TABLE public.p_1 PARTITION OF public.p FOR VALUES FROM (0) TO (10);
INSERT INTO public.p (id, a) VALUES (1, 3);
-- A partition with an expression of its own, which the parent's change reaches too.
CREATE TABLE public.p_2 PARTITION OF public.p (b GENERATED ALWAYS AS (a * 5) STORED) FOR VALUES FROM (10) TO (20);
INSERT INTO public.p (id, a) VALUES (11, 3);
