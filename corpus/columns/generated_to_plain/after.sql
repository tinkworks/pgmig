-- The values are kept, and the columns can be written.
DO $$ BEGIN
    IF (SELECT b FROM public.t) <> 6 OR (SELECT b FROM public.retyped) <> 6 THEN
        RAISE EXCEPTION 'a value was lost';
    END IF;
END $$;
UPDATE public.t SET b = 1;
