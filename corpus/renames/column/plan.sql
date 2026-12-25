ALTER TABLE public.users RENAME COLUMN name TO full_name;
ALTER TABLE public.users RENAME CONSTRAINT users_name_not_null TO users_full_name_not_null;
