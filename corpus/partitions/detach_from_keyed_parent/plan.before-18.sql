ALTER TABLE public.t DETACH PARTITION public.t_2;
ALTER TABLE public.t DETACH PARTITION public.t_3;
ALTER TABLE public.t_3 DROP CONSTRAINT t_3_pkey;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_2_code_id_key TO t_2_code_unique;
