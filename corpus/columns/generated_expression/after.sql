DO $$ BEGIN
    IF (SELECT b FROM public.v) <> 9 THEN
        RAISE EXCEPTION 'the values are not those of the new expression';
    END IF;
END $$;
