CREATE TABLE public.t (id int);
CREATE MATERIALIZED VIEW public.mv AS SELECT 1 AS id WITH DATA;
COMMENT ON MATERIALIZED VIEW public.mv IS 'a materialized view';
