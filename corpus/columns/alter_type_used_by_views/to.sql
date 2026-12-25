-- The views that read the column, directly or through another view, go before the change and come back after it.
-- Each view reads two relations: Postgres 15 qualifies the columns of a view over one, later versions do not.
CREATE TABLE public.t (id bigint, name text, note varchar(10));
CREATE TABLE public.one (k int);
CREATE VIEW public.reads_it WITH (security_barrier = true) AS SELECT t.name FROM public.t, public.one WHERE t.id > one.k;
COMMENT ON VIEW public.reads_it IS 'kept';
CREATE VIEW public.over_it AS SELECT reads_it.name FROM public.reads_it, public.one;
CREATE VIEW public.shows_it AS SELECT t.id, t.name FROM public.t, public.one;
CREATE MATERIALIZED VIEW public.stored AS SELECT over_it.name FROM public.over_it, public.one;
CREATE INDEX stored_name ON public.stored (name);
CREATE VIEW public.not_in_the_way AS SELECT t.name FROM public.t, public.one;
