DO $$ BEGIN
    IF (SELECT array_agg(b ORDER BY id) FROM public.r) <> '{28,15,4}' THEN
        RAISE EXCEPTION 'the values are not those of the expressions';
    END IF;
END $$;
