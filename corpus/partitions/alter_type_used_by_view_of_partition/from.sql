CREATE TABLE public.p (id int, v int) PARTITION BY LIST (id);
CREATE TABLE public.p1 PARTITION OF public.p FOR VALUES IN (1);
CREATE VIEW public.v AS SELECT id FROM public.p1 WHERE v > 0;
