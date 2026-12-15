CREATE TABLE public.t (id int);
CREATE VIEW public.v WITH (security_barrier = true, check_option = 'cascaded') AS SELECT id FROM public.t;
CREATE VIEW public.w AS SELECT id FROM public.t;
