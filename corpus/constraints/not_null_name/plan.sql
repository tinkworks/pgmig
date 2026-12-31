CREATE TABLE public.u (
    id integer CONSTRAINT u_required NOT NULL,
    other integer NOT NULL
);
ALTER TABLE public.t ADD COLUMN "New" integer DEFAULT 1 CONSTRAINT "New required" NOT NULL;
ALTER TABLE public.t ALTER COLUMN note SET NOT NULL;
ALTER TABLE public.t RENAME CONSTRAINT t_id_not_null TO id_required;
ALTER TABLE public.t RENAME CONSTRAINT t_note_not_null TO note_required;
