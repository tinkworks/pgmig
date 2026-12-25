CREATE TABLE public.levels (
    id integer NOT NULL,
    name text NOT NULL,
    above integer,
    CONSTRAINT levels_pkey PRIMARY KEY (id)
);
INSERT INTO public.levels (id, name, above) VALUES
    ('2', 'bottom', '9'),
    ('9', 'middle', '10'),
    ('10', 'top', NULL);
ALTER TABLE public.levels ADD CONSTRAINT levels_above_fkey FOREIGN KEY (above) REFERENCES public.levels(id);
