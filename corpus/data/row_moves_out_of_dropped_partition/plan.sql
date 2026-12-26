CREATE TABLE public.t_2 PARTITION OF public.t FOR VALUES FROM (100) TO (200);
UPDATE public.t SET k = '110' WHERE id = '1';
DROP TABLE public.t_1;
