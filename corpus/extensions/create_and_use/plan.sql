CREATE EXTENSION citext;
CREATE EXTENSION pgcrypto;
CREATE TABLE public.users (
    id integer NOT NULL,
    email public.citext NOT NULL,
    token bytea DEFAULT public.digest('x'::text, 'sha256'::text),
    CONSTRAINT users_pkey PRIMARY KEY (id)
);
