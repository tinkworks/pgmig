CREATE TABLE public.fresh (
    a integer,
    b integer GENERATED ALWAYS AS ((a * 2)) STORED
);
ALTER TABLE public.t ADD COLUMN c integer GENERATED ALWAYS AS ((a + b)) STORED;
DROP TABLE public.gone;
