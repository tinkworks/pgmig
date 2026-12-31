ALTER TABLE public.t DETACH PARTITION public.t_2;
ALTER TABLE public.t_2 ALTER COLUMN v DROP DEFAULT;
ALTER TABLE public.t_2 RENAME CONSTRAINT t_id_not_null TO t_2_id_not_null;
COMMENT ON TABLE public.t_2 IS 'archived';
