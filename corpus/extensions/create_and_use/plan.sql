CREATE EXTENSION citext WITH SCHEMA public;
CREATE EXTENSION pgcrypto WITH SCHEMA public;
CREATE TABLE public.users (
    id integer NOT NULL,
    email citext NOT NULL,
    token bytea DEFAULT digest('x'::text, 'sha256'::text),
    CONSTRAINT users_pkey PRIMARY KEY (id)
);
