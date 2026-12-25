ALTER TABLE public.parents RENAME TO guardians;
ALTER TABLE public.guardians RENAME CONSTRAINT parents_id_not_null TO guardians_id_not_null;
