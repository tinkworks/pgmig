CREATE UNLOGGED TABLE public.c (
    id integer
);
ALTER TABLE public.a SET UNLOGGED;
ALTER TABLE public.b SET LOGGED;
