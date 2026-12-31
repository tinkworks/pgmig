ALTER TABLE public.t DETACH PARTITION public.t_2;
DROP INDEX public.t_2_by_v;
ALTER TABLE public.u DROP CONSTRAINT t_2_unique_id;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_2_id_key TO t_2_unique_id;
ALTER INDEX public.t_2_v_idx RENAME TO t_2_by_v;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_id_not_null TO t_2_id_not_null;
