CREATE TABLE public.t (id integer, name text);
CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER trg AFTER UPDATE OF name ON public.t FOR EACH STATEMENT EXECUTE FUNCTION public.trg();
