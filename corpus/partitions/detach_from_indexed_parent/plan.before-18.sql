ALTER TABLE public.t DETACH PARTITION public.t_2;
ALTER TABLE public.t DETACH PARTITION public.t_3;
DROP INDEX public.t_3_w_idx;
ALTER INDEX public.t_2_w_idx RENAME TO t_2_by_w;
