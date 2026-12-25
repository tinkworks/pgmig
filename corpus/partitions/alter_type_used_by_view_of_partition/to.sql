-- The parent's change reaches the partition the view reads.
CREATE TABLE public.p (id int, v bigint) PARTITION BY LIST (id);
CREATE TABLE public.p1 PARTITION OF public.p FOR VALUES IN (1);
CREATE TABLE public.one (k int);
CREATE VIEW public.v AS SELECT p1.id FROM public.p1, public.one WHERE p1.v > one.k;
