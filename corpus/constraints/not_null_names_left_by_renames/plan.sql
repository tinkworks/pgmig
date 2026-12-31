CREATE TABLE public.users (
    id integer CONSTRAINT users_id_not_null NOT NULL,
    name text CONSTRAINT users_name_not_null NOT NULL
);
ALTER TABLE public.accounts RENAME CONSTRAINT users_name_not_null TO accounts_full_name_not_null;
ALTER TABLE public.accounts RENAME CONSTRAINT users_id_not_null TO accounts_id_not_null;
ALTER TABLE public.t RENAME CONSTRAINT t_a_not_null TO t_b_not_null;
ALTER TABLE public.t ADD COLUMN a integer CONSTRAINT t_a_not_null NOT NULL;
