CREATE TABLE public.u (
    id integer NOT NULL,
    other integer NOT NULL
);
ALTER TABLE public.t ADD COLUMN "New" integer DEFAULT 1 NOT NULL;
ALTER TABLE public.t ALTER COLUMN note SET NOT NULL;
