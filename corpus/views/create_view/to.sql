CREATE TABLE public.t (id int, name text);
CREATE VIEW public.v AS SELECT 1 AS id;
COMMENT ON VIEW public.v IS 'a view';
