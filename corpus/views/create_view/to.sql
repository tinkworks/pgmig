CREATE TABLE public.t (id int, name text);
CREATE VIEW public.v AS SELECT id, name FROM public.t;
COMMENT ON VIEW public.v IS 'a view';
