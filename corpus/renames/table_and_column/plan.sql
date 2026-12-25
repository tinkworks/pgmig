ALTER TABLE public.users RENAME TO accounts;
ALTER TABLE public.accounts RENAME COLUMN name TO display_name;
ALTER TABLE public.accounts RENAME CONSTRAINT users_id_not_null TO accounts_id_not_null;
