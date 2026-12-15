CREATE TABLE public.t (
    id integer,
    name text
);
CREATE VIEW public.v AS SELECT 1 AS id;
COMMENT ON VIEW public.v IS 'a view';
