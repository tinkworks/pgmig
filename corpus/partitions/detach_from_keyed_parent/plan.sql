ALTER TABLE public.t DETACH PARTITION public.t_2;
ALTER TABLE public.t DETACH PARTITION public.t_3;
ALTER TABLE public.t_3 DROP CONSTRAINT t_3_pkey;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_2_code_id_key TO t_2_code_unique;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_code_not_null TO t_2_code_not_null;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_id_not_null TO t_2_id_not_null;
ALTER TABLE public.t_3 RENAME CONSTRAINT t_code_not_null TO t_3_code_not_null;
ALTER TABLE public.t_3 RENAME CONSTRAINT t_id_not_null TO t_3_id_not_null;
