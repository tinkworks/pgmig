CREATE TABLE public.t (
    id integer
);
CREATE MATERIALIZED VIEW public.mv AS SELECT id
   FROM public.t WITH DATA;
COMMENT ON MATERIALIZED VIEW public.mv IS 'a materialized view';
