CREATE TABLE public.c (
    id integer NOT NULL,
    qty integer,
    CONSTRAINT c_pkey PRIMARY KEY (id),
    CONSTRAINT qty_max CHECK ((qty < 100))
);
CREATE TABLE public.f (
    id integer NOT NULL,
    c_id integer,
    CONSTRAINT f_pkey PRIMARY KEY (id)
);
ALTER TABLE public.f ADD CONSTRAINT f_c FOREIGN KEY (c_id) REFERENCES public.c(id);
