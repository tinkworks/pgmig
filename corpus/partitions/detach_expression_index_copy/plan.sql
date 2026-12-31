ALTER TABLE public.t DETACH PARTITION public.t_1;
ALTER TABLE public.t DETACH PARTITION public.t_2;
DROP INDEX public.t_2_lower_idx;
ALTER INDEX public.t_1_lower_idx RENAME TO t_1_by_lower_v;
ALTER TABLE public.t_1 RENAME CONSTRAINT t_id_not_null TO t_1_id_not_null;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_id_not_null TO t_2_id_not_null;
