ALTER TABLE public.p DETACH PARTITION public.c;
ALTER TABLE public.c RENAME CONSTRAINT p_id_not_null TO c_id_not_null;
ALTER TABLE public.c RENAME CONSTRAINT p_v_not_null TO v_required;
ALTER TABLE public.d RENAME CONSTRAINT d_w_not_null TO w_required;
