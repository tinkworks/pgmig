-- The views that read the column, directly or through another view, go before the change and come back after it.
CREATE TABLE public.t (id bigint, name text, note varchar(10));
CREATE VIEW public.reads_it WITH (security_barrier = true) AS SELECT name FROM public.t WHERE id > 1;
COMMENT ON VIEW public.reads_it IS 'kept';
CREATE VIEW public.over_it AS SELECT name FROM public.reads_it;
CREATE VIEW public.shows_it AS SELECT id, name FROM public.t;
CREATE MATERIALIZED VIEW public.stored AS SELECT name FROM public.over_it;
CREATE INDEX stored_name ON public.stored (name);
CREATE VIEW public.not_in_the_way AS SELECT name FROM public.t;
