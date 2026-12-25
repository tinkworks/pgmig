ALTER SEQUENCE public.users_id_seq RENAME TO users_user_id_seq;
ALTER TABLE public.users RENAME COLUMN id TO user_id;
ALTER TABLE public.users RENAME CONSTRAINT users_id_not_null TO users_user_id_not_null;
