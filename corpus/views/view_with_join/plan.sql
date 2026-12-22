CREATE OR REPLACE VIEW public.v AS SELECT u.id,
    t.price
   FROM public.u
     JOIN public.t ON t.id = u.t_id;
