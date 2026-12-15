CREATE TABLE public.t (id int);
CREATE VIEW public.v AS SELECT id FROM public.t;
CREATE VIEW public.w WITH (security_barrier = true, security_invoker = true, check_option = 'local') AS SELECT id FROM public.t;
