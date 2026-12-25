CREATE TABLE public.t (id integer, name text);
CREATE FUNCTION public.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER trg BEFORE INSERT ON public.t FOR EACH ROW EXECUTE FUNCTION public.trg();
ALTER TABLE public.t DISABLE TRIGGER trg;
