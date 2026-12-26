CREATE TABLE public.p (id int, a int, b int) PARTITION BY RANGE (id);
CREATE TABLE public.p_1 PARTITION OF public.p FOR VALUES FROM (0) TO (10);
